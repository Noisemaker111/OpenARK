use super::*;

impl GameplayWorld {
    /// Executes boot-time lifecycle events (`ReceiveBeginPlay` / `BeginPlay` / `BPServerInitialize`)
    /// on every registered mod world singleton using the live `ArkNativeHost` context and flushes
    /// deferred pending-kill actors at the end of initialization.
    pub fn run_bp_singleton_boot(
        &mut self,
        world: &mut World,
        physics: &mut PhysicsWorld,
        mod_runtime: &mut ModRuntime,
    ) {
        let singletons: Vec<(ObjectId, VmObjectId, String)> = self.bp_singletons.clone();
        if singletons.is_empty() {
            return;
        }
        self.with_live_bp_context(world, physics, mod_runtime, |gp| {
            for (wid, vm_id, cls) in singletons {
                if gp.bp_host.world.objects().is_alive(wid) {
                    gp.bp_host.vm_to_world.insert(vm_id, wid);
                    gp.bp_host.world_to_vm.insert(wid, vm_id);
                }
                let pkg = gp
                    .bp_singleton_packages
                    .get(&cls.to_ascii_lowercase())
                    .cloned();
                if let Some((fn_name, func)) = find_bp_class_function(
                    &gp.bp_host,
                    &cls,
                    &["receivebeginplay", "beginplay", "bpserverinitialize"],
                ) {
                    let mut args = build_default_bp_args(&func);
                    let caller = format!("{cls}::{fn_name}");
                    gp.bp_host.set_active_caller(Some(&caller), pkg.as_deref());
                    gp.bp_calls_run += 1;
                    match gp.bp_vm.exec_function(&mut gp.bp_host, vm_id, &func, &mut args) {
                        Ok(_) => gp.bp_boot_calls_ok += 1,
                        Err(_) => {
                            gp.bp_boot_calls_err += 1;
                            gp.bp_errors += 1;
                        }
                    }
                    gp.bp_host.set_active_caller(None, None);
                }
            }
            let flushed = gp.bp_host.flush_pending_kill();
            gp.bp_pending_kill_flushed += flushed as u64;
            gp.bp_host.world.flush_pending_kill();
        });
    }

    /// Ticks registered Blueprint world singletons (`ReceiveTick`) and any fired Blueprint
    /// `FTimerManager` callbacks inside the live `ArkNativeHost` context, flushing deferred
    /// pending-kill objects at the end of the tick.
    pub fn tick_bp_singletons_live(
        &mut self,
        world: &mut World,
        physics: &mut PhysicsWorld,
        mod_runtime: &mut ModRuntime,
        dt: f32,
        fired_bp_timers: &[u64],
    ) {
        if self.bp_singletons.is_empty() && fired_bp_timers.is_empty() && self.bp_host.pending_kill.is_empty() {
            return;
        }
        self.with_live_bp_context(world, physics, mod_runtime, |gp| {
            gp.bp_host.last_delta_seconds = dt;
            // Boot registers every loaded actor with a tick event here, dinos
            // included. A stasised dino's AI does not tick (see
            // `update_stasis_bubble`), and stock suspends the actor with it,
            // so its Blueprint `ReceiveTick` must not run either: on the
            // Island save that was ~1,473 VM executions per tick for far-away
            // Mantas/Argents/Paras (~80 ms/tick), all for actors whose native
            // AI is frozen. The gate only engages once the stasis system is
            // live (a joined player or an awakened dino exists); the parity
            // probe path, which never populates either, keeps ticking every
            // registered actor exactly as before. Fired BP timers below are
            // unaffected: they run on the timer manager, not the tick path.
            let stasis_engaged = !gp.players.is_empty() || !gp.active_dinos.is_empty();
            // Per-tick caches: thousands of registered actors share a handful
            // of classes, so the class-chain walk and package lookup happen
            // once per class per tick instead of once per actor.
            let mut tick_fn_cache: HashMap<String, Option<(String, Rc<CompiledFunction>)>> = HashMap::new();
            let mut pkg_cache: HashMap<String, Option<String>> = HashMap::new();
            for idx in 0..gp.bp_singletons.len() {
                let (wid, vm_id) = (gp.bp_singletons[idx].0, gp.bp_singletons[idx].1);
                if stasis_engaged
                    && gp.dino_stubs.contains_key(&wid)
                    && !gp.active_dinos.contains_key(&wid)
                {
                    continue;
                }
                let cls = gp.bp_singletons[idx].2.clone();
                if !gp.bp_host.is_valid_object(vm_id) {
                    continue;
                }
                let pkg = pkg_cache
                    .entry(cls.clone())
                    .or_insert_with(|| gp.bp_singleton_packages.get(&cls.to_ascii_lowercase()).cloned())
                    .clone();
                let tick_fn = tick_fn_cache
                    .entry(cls.clone())
                    .or_insert_with(|| find_bp_class_function(&gp.bp_host, &cls, &["receivetick"]))
                    .clone();
                if let Some((fn_name, func)) = tick_fn
                {
                    let mut args = build_default_bp_args(&func);
                    if let Some(first) = args.first_mut() {
                        *first = VmValue::Float(dt);
                    } else {
                        args.push(VmValue::Float(dt));
                    }
                    let caller = format!("{cls}::{fn_name}");
                    gp.bp_host.set_active_caller(Some(&caller), pkg.as_deref());
                    gp.bp_calls_run += 1;
                    let start = gp.bp_tick_costs.as_ref().map(|_| std::time::Instant::now());
                    let result = gp.bp_vm.exec_function(&mut gp.bp_host, vm_id, &func, &mut args);
                    if let (Some(start), Some(costs)) = (start, &mut gp.bp_tick_costs) {
                        let elapsed = start.elapsed();
                        let cost = costs.entry(cls).or_default();
                        cost.calls += 1;
                        cost.elapsed += elapsed;
                        match &result {
                            Ok(call) => cost.steps += call.steps,
                            Err(_) => cost.failed += 1,
                        }
                    }
                    match result {
                        Ok(_) => gp.bp_tick_calls_ok += 1,
                        Err(_) => {
                            gp.bp_tick_calls_err += 1;
                            gp.bp_errors += 1;
                        }
                    }
                    gp.bp_host.set_active_caller(None, None);
                }
            }

            // Execute any fired Blueprint named timers scheduled via `SetTimer`/`SetTimerByFunctionName`.
            for &cb_id in fired_bp_timers {
                let Some((owner_vm, fn_name)) = gp.bp_host.timer_callbacks.get(&cb_id).cloned()
                else {
                    continue;
                };
                if !gp.bp_host.is_valid_object(owner_vm) {
                    continue;
                }
                let Some(cls) = gp.bp_host.get_class_name(owner_vm) else {
                    continue;
                };
                let fn_lower = fn_name.to_ascii_lowercase();
                if let Some((_, func)) =
                    find_bp_class_function(&gp.bp_host, &cls, &[fn_lower.as_str()])
                {
                    let mut args = build_default_bp_args(&func);
                    let caller = format!("{cls}::{fn_name}");
                    gp.bp_host.set_active_caller(Some(&caller), None);
                    gp.bp_calls_run += 1;
                    match gp.bp_vm.exec_function(&mut gp.bp_host, owner_vm, &func, &mut args) {
                        Ok(_) => gp.bp_timers_fired += 1,
                        Err(_) => gp.bp_errors += 1,
                    }
                    gp.bp_host.set_active_caller(None, None);
                }
            }

            let flushed = gp.bp_host.flush_pending_kill();
            gp.bp_pending_kill_flushed += flushed as u64;
            gp.bp_host.world.flush_pending_kill();
        });
    }

    /// Standalone singleton tick helper (flushes pending-kill on `bp_host`).
    pub fn tick_bp_singletons(&mut self, dt: f32) {
        let singletons: Vec<(VmObjectId, String)> = self
            .bp_singletons
            .iter()
            .map(|(_, vm_id, cls)| (*vm_id, cls.clone()))
            .collect();
        self.bp_host.last_delta_seconds = dt;
        for (vm_id, cls) in singletons {
            if !self.bp_host.is_valid_object(vm_id) {
                continue;
            }
            if let Some((_, func)) = find_bp_class_function(&self.bp_host, &cls, &["receivetick"]) {
                let mut args = [VmValue::Float(dt)];
                self.bp_calls_run += 1;
                match self
                    .bp_vm
                    .exec_function(&mut self.bp_host, vm_id, &func, &mut args)
                {
                    Ok(_) => self.bp_tick_calls_ok += 1,
                    Err(_) => {
                        self.bp_tick_calls_err += 1;
                        self.bp_errors += 1;
                    }
                }
            }
        }
        let flushed = self.bp_host.flush_pending_kill();
        self.bp_pending_kill_flushed += flushed as u64;
    }
}
