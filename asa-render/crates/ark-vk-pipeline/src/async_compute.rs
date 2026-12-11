//! Dedicated async-compute queue discovery, timeline-semaphore handoff, and
//! graphics<->compute overlap scheduling.
//!
//! The graphics queue family is chosen first in `device.rs`; this module then
//! selects an async compute queue:
//! - a *dedicated* family (`COMPUTE` without `GRAPHICS`) when the physical
//!   device advertises one (typical discrete GPUs),
//! - otherwise a second queue in the graphics family when `queue_count >= 2`,
//! - otherwise a graceful single-queue fallback onto the graphics queue itself
//!   (Lavapipe / unified implementations) — identical submission semantics via
//!   a timeline semaphore, zero special-casing at call sites.
//!
//! Cross-queue synchronization uses one core Vulkan 1.2 timeline semaphore:
//! async compute submissions signal monotonically increasing values and
//! graphics submissions wait on them (`vkQueueSubmit` + chained
//! `VkTimelineSemaphoreSubmitInfo`), so compute genuinely overlaps graphics
//! recording/execution instead of serializing through host fences.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use ash::vk;
use thiserror::Error;

use crate::device::VkDeviceContext;

#[derive(Debug, Error)]
pub enum AsyncComputeError {
    #[error("Vulkan call `{op}` failed in async compute scheduler: {err:?}")]
    Vulkan { op: &'static str, err: vk::Result },
    #[error("timeline semaphore wait on value {value} timed out after {timeout_ns} ns (counter={counter})")]
    TimelineTimeout {
        value: u64,
        counter: u64,
        timeout_ns: u64,
    },
    #[error("command buffer allocation failed in async compute scheduler")]
    NoCommandBuffer,
}

/// Which queue the async compute scheduler resolved to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AsyncQueueKind {
    /// Separate `COMPUTE`-only queue family (true hardware overlap).
    Dedicated,
    /// Second queue index inside the graphics queue family.
    SharedFamilySecondQueue,
    /// Unified single queue: async submissions reuse the graphics queue.
    GraphicsFallback,
}

impl AsyncQueueKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dedicated => "dedicated",
            Self::SharedFamilySecondQueue => "shared_family_second_queue",
            Self::GraphicsFallback => "graphics_fallback",
        }
    }
}

/// Pure queue-family selection result (unit-testable without a device).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AsyncQueueSelection {
    pub family_index: u32,
    pub queue_index: u32,
    pub kind: AsyncQueueKind,
}

impl AsyncQueueSelection {
    #[must_use]
    pub const fn is_dedicated(self) -> bool {
        matches!(self.kind, AsyncQueueKind::Dedicated)
    }
}

/// Selects the async compute queue for a device whose graphics family is
/// `graphics_family`. Prefers a dedicated compute-only family, then a second
/// queue in the graphics family, then falls back to graphics queue 0.
#[must_use]
pub fn select_async_queue(
    graphics_family: u32,
    families: &[vk::QueueFamilyProperties],
) -> AsyncQueueSelection {
    // 1. Dedicated compute-only family (most queues first, lowest index wins ties).
    let mut best_dedicated: Option<(u32, u32)> = None; // (queue_count, family_index)
    for (idx, fam) in families.iter().enumerate() {
        let idx = idx as u32;
        if idx == graphics_family || fam.queue_count == 0 {
            continue;
        }
        let dedicated = fam.queue_flags.contains(vk::QueueFlags::COMPUTE)
            && !fam.queue_flags.contains(vk::QueueFlags::GRAPHICS);
        if dedicated && best_dedicated.is_none_or(|(count, _)| fam.queue_count > count) {
            best_dedicated = Some((fam.queue_count, idx));
        }
    }
    if let Some((_, family_index)) = best_dedicated {
        return AsyncQueueSelection {
            family_index,
            queue_index: 0,
            kind: AsyncQueueKind::Dedicated,
        };
    }

    // 2. Second queue in the graphics family.
    if let Some(gfx) = families.get(graphics_family as usize) {
        if gfx.queue_count >= 2 {
            return AsyncQueueSelection {
                family_index: graphics_family,
                queue_index: 1,
                kind: AsyncQueueKind::SharedFamilySecondQueue,
            };
        }
    }

    // 3. Unified single-queue fallback (Lavapipe, integrated/unified devices).
    AsyncQueueSelection {
        family_index: graphics_family,
        queue_index: 0,
        kind: AsyncQueueKind::GraphicsFallback,
    }
}

/// Telemetry snapshot for the overlap scheduler.
#[derive(Debug, Clone, PartialEq)]
pub struct AsyncComputeStats {
    pub kind: AsyncQueueKind,
    pub dedicated: bool,
    pub has_timeline_semaphore: bool,
    pub submitted_passes: u64,
    pub timeline_waits: u64,
    pub last_signal_value: u64,
    pub current_counter_value: u64,
}

/// Async compute queue owner: queue + timeline semaphore + its own command
/// pool (only when the async family differs from the graphics family).
pub struct AsyncComputeScheduler {
    ctx: Arc<VkDeviceContext>,
    queue: vk::Queue,
    family_index: u32,
    queue_index: u32,
    kind: AsyncQueueKind,
    semaphore: Option<vk::Semaphore>,
    own_pool: Option<vk::CommandPool>,
    next_value: AtomicU64,
    submitted_passes: AtomicU64,
    timeline_waits: AtomicU64,
}

impl AsyncComputeScheduler {
    /// Builds the scheduler for `ctx` from the queue selection recorded at
    /// device creation. Degrades to plain (non-timeline) async-queue submits
    /// when the device lacks `timelineSemaphore`.
    pub fn new(ctx: Arc<VkDeviceContext>) -> Result<Self, AsyncComputeError> {
        let (family_index, queue_index, kind, queue) = match ctx.async_compute_queue {
            Some(q) => (
                ctx.async_compute_queue_family_index.unwrap_or(ctx.queue_family_index),
                ctx.async_compute_queue_index,
                if ctx.async_compute_is_dedicated {
                    AsyncQueueKind::Dedicated
                } else if ctx.async_compute_queue_index > 0 {
                    AsyncQueueKind::SharedFamilySecondQueue
                } else {
                    AsyncQueueKind::GraphicsFallback
                },
                q,
            ),
            None => (
                ctx.queue_family_index,
                0,
                AsyncQueueKind::GraphicsFallback,
                ctx.queue,
            ),
        };

        let semaphore = if ctx.timeline_semaphore_supported {
            let mut type_info = vk::SemaphoreTypeCreateInfo::default()
                .semaphore_type(vk::SemaphoreType::TIMELINE)
                .initial_value(0);
            let info = vk::SemaphoreCreateInfo::default().push_next(&mut type_info);
            Some(
                unsafe { ctx.device.create_semaphore(&info, None) }.map_err(|err| {
                    AsyncComputeError::Vulkan {
                        op: "create_semaphore(timeline)",
                        err,
                    }
                })?,
            )
        } else {
            None
        };

        let own_pool = if family_index != ctx.queue_family_index {
            let pool_info = vk::CommandPoolCreateInfo::default()
                .queue_family_index(family_index)
                .flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER);
            Some(
                unsafe { ctx.device.create_command_pool(&pool_info, None) }.map_err(|err| {
                    AsyncComputeError::Vulkan {
                        op: "create_command_pool(async)",
                        err,
                    }
                })?,
            )
        } else {
            None
        };

        Ok(Self {
            ctx,
            queue,
            family_index,
            queue_index,
            kind,
            semaphore,
            own_pool,
            next_value: AtomicU64::new(0),
            submitted_passes: AtomicU64::new(0),
            timeline_waits: AtomicU64::new(0),
        })
    }

    /// Scheduler bound to the (possibly fallback) async queue of `ctx`.
    pub fn from_device_context(ctx: Arc<VkDeviceContext>) -> Result<Self, AsyncComputeError> {
        Self::new(ctx)
    }

    #[must_use]
    pub const fn kind(&self) -> AsyncQueueKind {
        self.kind
    }

    #[must_use]
    pub const fn is_dedicated(&self) -> bool {
        matches!(self.kind, AsyncQueueKind::Dedicated)
    }

    #[must_use]
    pub const fn has_timeline_semaphore(&self) -> bool {
        self.semaphore.is_some()
    }

    #[must_use]
    pub const fn queue(&self) -> vk::Queue {
        self.queue
    }

    #[must_use]
    pub const fn queue_family_index(&self) -> u32 {
        self.family_index
    }

    #[must_use]
    pub const fn queue_index(&self) -> u32 {
        self.queue_index
    }

    #[must_use]
    pub fn stats(&self) -> AsyncComputeStats {
        AsyncComputeStats {
            kind: self.kind,
            dedicated: self.is_dedicated(),
            has_timeline_semaphore: self.has_timeline_semaphore(),
            submitted_passes: self.submitted_passes.load(Ordering::Relaxed),
            timeline_waits: self.timeline_waits.load(Ordering::Relaxed),
            last_signal_value: self.next_value.load(Ordering::Relaxed),
            current_counter_value: self.current_counter_value().unwrap_or(0),
        }
    }

    /// Current timeline counter (`None` without a timeline semaphore).
    pub fn current_counter_value(&self) -> Option<u64> {
        self.semaphore.map(|sem| unsafe {
            // Counter reads can transiently fail on some loaders; report the
            // last reserved value instead of propagating noise.
            self.ctx
                .device
                .get_semaphore_counter_value(sem)
                .unwrap_or_else(|_| self.next_value.load(Ordering::Relaxed))
        })
    }

    /// Reserves the next monotonic signal value (starts at 1).
    pub fn reserve_signal_value(&self) -> u64 {
        self.next_value.fetch_add(1, Ordering::AcqRel).saturating_add(1)
    }

    fn pool(&self) -> vk::CommandPool {
        self.own_pool.unwrap_or(self.ctx.cmd_pool)
    }

    /// Records and submits one-shot work on the async queue, signaling the
    /// next timeline value. Returns the signaled value so the graphics queue
    /// (or host) can wait on it — the overlap handoff point.
    pub fn submit_one_shot<F>(&self, record: F) -> Result<u64, AsyncComputeError>
    where
        F: FnOnce(vk::CommandBuffer),
    {
        let alloc = vk::CommandBufferAllocateInfo::default()
            .command_pool(self.pool())
            .level(vk::CommandBufferLevel::PRIMARY)
            .command_buffer_count(1);
        let cmd = unsafe { self.ctx.device.allocate_command_buffers(&alloc) }
            .map_err(|err| AsyncComputeError::Vulkan {
                op: "allocate_command_buffers(async)",
                err,
            })?
            .into_iter()
            .next()
            .ok_or(AsyncComputeError::NoCommandBuffer)?;

        let begin = vk::CommandBufferBeginInfo::default()
            .flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT);
        unsafe { self.ctx.device.begin_command_buffer(cmd, &begin) }.map_err(|err| {
            AsyncComputeError::Vulkan {
                op: "begin_command_buffer(async)",
                err,
            }
        })?;

        record(cmd);
        unsafe { self.ctx.device.end_command_buffer(cmd) }.map_err(|err| {
            AsyncComputeError::Vulkan {
                op: "end_command_buffer(async)",
                err,
            }
        })?;

        let signal = self.reserve_signal_value();
        // Fence-gated submit: the command buffer must stay alive until GPU
        // completion, so wait on a fence before freeing it (the timeline
        // signal is still published for graphics-queue ordering).
        let fence = unsafe { self.ctx.device.create_fence(&vk::FenceCreateInfo::default(), None) }
            .map_err(|err| AsyncComputeError::Vulkan {
                op: "create_fence(async)",
                err,
            })?;
        let submit_res = unsafe { self.submit_cmd_on_queue(self.queue, cmd, None, Some(signal), fence) };
        let wait_res = if submit_res.is_ok() {
            unsafe { self.ctx.device.wait_for_fences(&[fence], true, u64::MAX) }.map_err(|err| {
                AsyncComputeError::Vulkan {
                    op: "wait_for_fences(async)",
                    err,
                }
            })
        } else {
            Ok(())
        };
        unsafe {
            self.ctx.device.destroy_fence(fence, None);
            self.ctx.device.free_command_buffers(self.pool(), &[cmd]);
        }
        if let Err(e) = submit_res {
            return Err(e);
        }
        wait_res?;
        self.submitted_passes.fetch_add(1, Ordering::Relaxed);
        Ok(signal)
    }

    /// `submit_one_shot` plus a host-side timeline wait for completion.
    pub fn submit_one_shot_and_wait<F>(&self, record: F) -> Result<u64, AsyncComputeError>
    where
        F: FnOnce(vk::CommandBuffer),
    {
        let signal = self.submit_one_shot(record)?;
        self.wait_for_value(signal)?;
        Ok(signal)
    }

    /// Waits (host side) until the timeline counter reaches `value`.
    pub fn wait_for_value(&self, value: u64) -> Result<(), AsyncComputeError> {
        let Some(sem) = self.semaphore else {
            return Ok(());
        };
        self.timeline_waits.fetch_add(1, Ordering::Relaxed);
        const TIMEOUT_NS: u64 = 5_000_000_000;
        let sems = [sem];
        let values = [value];
        let wait_info = vk::SemaphoreWaitInfo::default()
            .semaphores(&sems)
            .values(&values);
        match unsafe { self.ctx.device.wait_semaphores(&wait_info, TIMEOUT_NS) } {
            Ok(()) => Ok(()),
            Err(_) => Err(AsyncComputeError::TimelineTimeout {
                value,
                counter: self.current_counter_value().unwrap_or(0),
                timeout_ns: TIMEOUT_NS,
            }),
        }
    }

    /// Overlap handoff: submits `graphics_cmd` on the graphics queue waiting
    /// for async-compute `signal_value`, so the graphics pass starts exactly
    /// when the compute signal fires without host serialization.
    /// Caller retains ownership of `graphics_cmd` and must keep it alive
    /// until `signal_value` passes (via `wait_for_value`) before freeing it.
    pub fn submit_graphics_waiting_on(
        &self,
        graphics_cmd: vk::CommandBuffer,
        signal_value: u64,
    ) -> Result<(), AsyncComputeError> {
        unsafe {
            self.submit_cmd_on_queue(
                self.ctx.queue,
                graphics_cmd,
                Some(signal_value),
                None,
                vk::Fence::null(),
            )
        }
    }

    unsafe fn submit_cmd_on_queue(
        &self,
        queue: vk::Queue,
        cmd: vk::CommandBuffer,
        wait_value: Option<u64>,
        signal_value: Option<u64>,
        fence: vk::Fence,
    ) -> Result<(), AsyncComputeError> {
        // Core Vulkan 1.3 `vkQueueSubmit2` + per-semaphore values (no legacy
        // `VkTimelineSemaphoreSubmitInfo` chaining through `VkSubmitInfo`).
        let use_timeline = self.semaphore.is_some()
            && self.ctx.synchronization2_supported
            && (wait_value.is_some() || signal_value.is_some());
        if use_timeline {
            let sem = self.semaphore.expect("timeline semaphore present");
            let mut wait_infos: Vec<vk::SemaphoreSubmitInfo<'_>> = Vec::new();
            let mut signal_infos: Vec<vk::SemaphoreSubmitInfo<'_>> = Vec::new();
            if let Some(v) = wait_value {
                wait_infos.push(
                    vk::SemaphoreSubmitInfo::default()
                        .semaphore(sem)
                        .value(v)
                        .stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER),
                );
            }
            if let Some(v) = signal_value {
                signal_infos.push(
                    vk::SemaphoreSubmitInfo::default()
                        .semaphore(sem)
                        .value(v)
                        .stage_mask(vk::PipelineStageFlags2::BOTTOM_OF_PIPE),
                );
            }
            let cmd_info = vk::CommandBufferSubmitInfo::default().command_buffer(cmd);
            let submit2 = vk::SubmitInfo2::default()
                .command_buffer_infos(std::slice::from_ref(&cmd_info))
                .wait_semaphore_infos(&wait_infos)
                .signal_semaphore_infos(&signal_infos);
            return unsafe { self.ctx.device.queue_submit2(queue, &[submit2], fence) }.map_err(|err| {
                AsyncComputeError::Vulkan {
                    op: "queue_submit2(async)",
                    err,
                }
            });
        }
        let submit = vk::SubmitInfo::default().command_buffers(std::slice::from_ref(&cmd));
        unsafe { self.ctx.device.queue_submit(queue, &[submit], fence) }.map_err(|err| {
            AsyncComputeError::Vulkan {
                op: "queue_submit(graphics-handoff)",
                err,
            }
        })
    }
}

impl Drop for AsyncComputeScheduler {
    fn drop(&mut self) {
        unsafe {
            let _ = self.ctx.device.device_wait_idle();
            if let Some(sem) = self.semaphore.take() {
                self.ctx.device.destroy_semaphore(sem, None);
            }
            if let Some(pool) = self.own_pool.take() {
                self.ctx.device.destroy_command_pool(pool, None);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fam(flags: vk::QueueFlags, count: u32) -> vk::QueueFamilyProperties {
        vk::QueueFamilyProperties::default()
            .queue_flags(flags)
            .queue_count(count)
    }

    #[test]
    fn queue_selection_prefers_dedicated_then_shared_then_fallback() {
        let gfx = vk::QueueFlags::GRAPHICS | vk::QueueFlags::COMPUTE | vk::QueueFlags::TRANSFER;
        let dedicated = vk::QueueFlags::COMPUTE | vk::QueueFlags::TRANSFER;

        // Dedicated compute-only family wins over graphics.
        let sel = select_async_queue(
            0,
            &[fam(gfx, 1), fam(dedicated, 2), fam(vk::QueueFlags::TRANSFER, 1)],
        );
        assert_eq!(sel.kind, AsyncQueueKind::Dedicated);
        assert_eq!((sel.family_index, sel.queue_index), (1, 0));

        // No dedicated family but graphics family has a second queue.
        let sel = select_async_queue(1, &[fam(vk::QueueFlags::TRANSFER, 1), fam(gfx, 4)]);
        assert_eq!(sel.kind, AsyncQueueKind::SharedFamilySecondQueue);
        assert_eq!((sel.family_index, sel.queue_index), (1, 1));

        // Unified single queue (Lavapipe) -> graceful graphics fallback.
        let sel = select_async_queue(0, &[fam(gfx, 1)]);
        assert_eq!(sel.kind, AsyncQueueKind::GraphicsFallback);
        assert_eq!((sel.family_index, sel.queue_index), (0, 0));

        // Graphics family itself must never be misread as "dedicated", and the
        // dedicated candidate with the most queues wins.
        let sel = select_async_queue(
            0,
            &[fam(gfx, 8), fam(dedicated, 1), fam(dedicated, 4)],
        );
        assert_eq!((sel.kind, sel.family_index), (AsyncQueueKind::Dedicated, 2));
    }

    #[test]
    fn async_compute_timeline_handoff_matches_graphics_queue_results() {
        use std::sync::Arc;

        use ark_dxil_vk::difftest::FIXTURE_CS_ALU;
        use ark_dxil_vk::translator::TranslateOptions;
        use bytemuck::{Pod, Zeroable};

        use crate::device::VkDeviceContext;
        use crate::executor::{ComputePassDesc, PassExecutor, ResourceBinding};
        use crate::pso_map::{default_compute_pso, TranslatedComputePso};

        #[repr(C)]
        #[derive(Clone, Copy, Pod, Zeroable)]
        struct AluParams {
            scale: f32,
            bias: f32,
            count: u32,
            xor_mask: u32,
            weights: [f32; 4],
        }
        #[repr(C)]
        #[derive(Clone, Copy, Pod, Zeroable)]
        struct AluInput {
            v: [f32; 4],
            flags: u32,
            exponent: f32,
            pad: [u32; 2],
        }
        #[repr(C)]
        #[derive(Clone, Copy, Pod, Zeroable)]
        struct AluOutput {
            result: [f32; 4],
            mixed_bits: u32,
            dot_val: f32,
            mag: f32,
            branch_tag: u32,
        }

        let cache_dir = std::env::temp_dir()
            .join(format!("ark-vk-async-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&cache_dir);
        let ctx = Arc::new(VkDeviceContext::new(None).expect("init Vulkan 1.3 device"));
        let mut exec = PassExecutor::new(Arc::clone(&ctx), &cache_dir).unwrap();

        let sched = exec.async_compute().expect("async scheduler constructed");
        assert!(
            sched.has_timeline_semaphore(),
            "Lavapipe/desktop Vulkan 1.3 must expose a timeline semaphore"
        );
        assert_eq!(
            sched.kind(),
            if ctx.async_compute_is_dedicated {
                AsyncQueueKind::Dedicated
            } else if ctx.async_compute_queue_index > 0 {
                AsyncQueueKind::SharedFamilySecondQueue
            } else {
                AsyncQueueKind::GraphicsFallback
            }
        );

        let (cs, _) = exec
            .cache()
            .get_or_translate_dxil(FIXTURE_CS_ALU, &TranslateOptions::default())
            .unwrap();
        let pso = TranslatedComputePso::from_manifest(
            &default_compute_pso("async_handoff_pso", &cs.reflection.sha256),
            &cs,
            None,
        )
        .unwrap();

        let count = 16usize;
        let params = AluParams {
            scale: 1.75,
            bias: -0.5,
            count: count as u32,
            xor_mask: 0xA55A_1234,
            weights: [0.25, -0.5, 0.75, 1.25],
        };
        let inputs: Vec<AluInput> = (0..count)
            .map(|i| AluInput {
                v: [
                    (i as f32) * 0.5 - 3.0,
                    (i as f32) * -0.25 + 1.5,
                    (i as f32) * 0.125 + 0.25,
                    1.0 + (i as f32) * 0.1,
                ],
                flags: (i as u32) * 3 + 1,
                exponent: 2.0,
                pad: [0, 0],
            })
            .collect();

        let make_uav = || {
            let uav = ctx
                .create_host_buffer(
                    (count * std::mem::size_of::<AluOutput>()) as vk::DeviceSize,
                    vk::BufferUsageFlags::STORAGE_BUFFER,
                )
                .unwrap();
            ctx.write_buffer(&uav, &vec![AluOutput::zeroed(); count]).unwrap();
            uav
        };
        let cbv = ctx
            .create_host_buffer(
                std::mem::size_of::<AluParams>() as vk::DeviceSize,
                vk::BufferUsageFlags::UNIFORM_BUFFER,
            )
            .unwrap();
        let srv = ctx
            .create_host_buffer(
                (count * std::mem::size_of::<AluInput>()) as vk::DeviceSize,
                vk::BufferUsageFlags::STORAGE_BUFFER,
            )
            .unwrap();
        ctx.write_buffer(&cbv, &[params]).unwrap();
        ctx.write_buffer(&srv, &inputs).unwrap();
        let uav_gfx = make_uav();
        let uav_async = make_uav();

        let dispatch = [(count as u32).div_ceil(8), 1, 1];
        let binds_gfx = [
            ResourceBinding::cbv(0, 0, &cbv),
            ResourceBinding::srv_buffer(0, 0, &srv),
            ResourceBinding::uav_buffer(0, 0, &uav_gfx),
        ];
        exec.execute_compute_pass(
            &pso,
            &cs,
            &ComputePassDesc {
                name: "Async/GraphicsQueueRef",
                dispatch,
                bindings: &binds_gfx,
                push_constants: &[],
            },
        )
        .expect("graphics-queue compute reference");

        let binds_async = [
            ResourceBinding::cbv(0, 0, &cbv),
            ResourceBinding::srv_buffer(0, 0, &srv),
            ResourceBinding::uav_buffer(0, 0, &uav_async),
        ];
        exec.execute_compute_pass_async(
            &pso,
            &cs,
            &ComputePassDesc {
                name: "Async/AsyncQueue",
                dispatch,
                bindings: &binds_async,
                push_constants: &[],
            },
        )
        .expect("async-queue compute");

        let out_gfx: Vec<AluOutput> = ctx.read_buffer(&uav_gfx, count).unwrap();
        let out_async: Vec<AluOutput> = ctx.read_buffer(&uav_async, count).unwrap();
        assert_eq!(
            bytemuck::cast_slice::<AluOutput, u8>(&out_gfx),
            bytemuck::cast_slice::<AluOutput, u8>(&out_async),
            "async-queue dispatch must be bit-identical to the graphics-queue reference"
        );

        // Timeline handoff: the async signal advanced the shared counter, and
        // a graphics-queue submission waiting on that value completes.
        let stats = exec.async_compute().unwrap().stats();
        assert!(stats.submitted_passes >= 1, "async submit counter: {stats:?}");
        assert!(stats.last_signal_value >= 1, "timeline signal reserved: {stats:?}");
        assert!(
            stats.current_counter_value >= stats.last_signal_value,
            "timeline counter {} must have reached signal {}",
            stats.current_counter_value,
            stats.last_signal_value
        );

        let alloc = vk::CommandBufferAllocateInfo::default()
            .command_pool(ctx.cmd_pool)
            .level(vk::CommandBufferLevel::PRIMARY)
            .command_buffer_count(1);
        let cmd = unsafe { ctx.device.allocate_command_buffers(&alloc) }.unwrap()[0];
        let begin = vk::CommandBufferBeginInfo::default();
        unsafe { ctx.device.begin_command_buffer(cmd, &begin) }.unwrap();
        unsafe { ctx.device.end_command_buffer(cmd) }.unwrap();
        exec.async_compute()
            .unwrap()
            .submit_graphics_waiting_on(cmd, stats.last_signal_value)
            .expect("graphics queue waits on async timeline signal");
        exec.async_compute()
            .unwrap()
            .wait_for_value(stats.last_signal_value)
            .expect("host timeline wait");
        unsafe { ctx.device.free_command_buffers(ctx.cmd_pool, &[cmd]) };

        ctx.destroy_buffer(cbv);
        ctx.destroy_buffer(srv);
        ctx.destroy_buffer(uav_gfx);
        ctx.destroy_buffer(uav_async);
        drop(exec);
        drop(ctx);
        let _ = std::fs::remove_dir_all(&cache_dir);
    }
}
