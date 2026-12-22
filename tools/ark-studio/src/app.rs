//! Interactive desktop window (`--window`) for OpenARK Mod Studio.
//!   Drag left mouse: orbit | Scroll: zoom | Space: play/pause | Arrows: scrub
//!   `[` / `]`: slow-mo / speed | `1..4`: biome spot | `G`: cycle armor | `R`: cycle rune stage
//!   `Y`: shiny toggle | `H`: HUD toggle | `C`: reset camera | `S`: save screenshot

use crate::assets::StudioAssets;
use crate::manifest::{FxSpec, StudioSceneManifest};
use crate::renderer::{OrbitCam, StudioRenderer};
use crate::scene::{SpotPreset, StudioConfig, SurvivorGear, eval_dodo_discover};
use std::path::Path;
use std::sync::Arc;
use std::time::Instant;
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::{ElementState, MouseButton, MouseScrollDelta, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop};
use winit::keyboard::{KeyCode, PhysicalKey};
use winit::window::{Window, WindowAttributes, WindowId};

pub struct StudioApp {
    manifest: StudioSceneManifest,
    cam: OrbitCam,
    window: Option<Arc<Window>>,
    surface: Option<wgpu::Surface<'static>>,
    assets: Option<StudioAssets>,
    renderer: Option<StudioRenderer>,
    playing: bool,
    show_hud: bool,
    speed: f32,
    time_s: f32,
    last_frame: Instant,
    dragging: bool,
    last_cursor: Option<(f64, f64)>,
}

impl StudioApp {
    pub fn run(manifest: StudioSceneManifest) -> Result<(), String> {
        let el = EventLoop::new().map_err(|e| format!("EventLoop: {e}"))?;
        let cam = OrbitCam::from_spec(manifest.camera);
        let mut app = Self {
            manifest, cam, window: None, surface: None, assets: None, renderer: None,
            playing: true, show_hud: true, speed: 1.0, time_s: 0.0,
            last_frame: Instant::now(), dragging: false, last_cursor: None,
        };
        el.run_app(&mut app).map_err(|e| format!("run_app: {e}"))
    }

    fn reload_scene(&mut self) {
        let Some(window) = self.window.clone() else { return };
        let sz = window.inner_size();
        match StudioAssets::load(&self.manifest) {
            Ok(assets) => {
                if let Ok((r, surf)) = StudioRenderer::new(&assets, &self.manifest, sz.width.max(320), sz.height.max(240), Some(window)) {
                    if let Some(surface) = surf {
                        let sc = wgpu::SurfaceConfiguration {
                            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_DST,
                            format: wgpu::TextureFormat::Rgba8Unorm,
                            color_space: wgpu::SurfaceColorSpace::default(),
                            width: sz.width.max(320), height: sz.height.max(240),
                            present_mode: wgpu::PresentMode::AutoVsync,
                            alpha_mode: wgpu::CompositeAlphaMode::Auto,
                            view_formats: vec![], desired_maximum_frame_latency: 2,
                        };
                        surface.configure(&r.device, &sc);
                        self.surface = Some(surface);
                    }
                    self.assets = Some(assets);
                    self.renderer = Some(r);
                }
            }
            Err(e) => eprintln!("ark-studio reload: {e}"),
        }
    }

    fn cfg(&self) -> StudioConfig {
        let (stage, shiny, level) = match self.manifest.fx {
            FxSpec::DinoDiscover { stage, shiny, level } => (stage, shiny, level),
            _ => (1, false, 1),
        };
        StudioConfig {
            species_bp: self.manifest.actor.bp.clone(),
            species_class: self.manifest.actor.class_name.clone(),
            dino_colors: self.manifest.actor.colors,
            stage, shiny, level,
            spot: self.manifest.spot,
            gear: self.manifest.survivor.gear,
            duration_s: self.manifest.duration_s,
            show_hud: self.show_hud,
            show_cost_overlay: self.show_hud,
        }
    }
}

impl ApplicationHandler for StudioApp {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() { return; }
        let attrs = WindowAttributes::default()
            .with_title(format!("OpenARK Mod Studio — {}", self.manifest.name))
            .with_inner_size(LogicalSize::new(1280.0, 720.0));
        if let Ok(win) = event_loop.create_window(attrs) {
            self.window = Some(Arc::new(win));
            self.reload_scene();
            self.last_frame = Instant::now();
        }
    }

    fn window_event(&mut self, event_loop: &ActiveEventLoop, _id: WindowId, event: WindowEvent) {
        match event {
            WindowEvent::CloseRequested => event_loop.exit(),
            WindowEvent::MouseInput { state, button: MouseButton::Left, .. } => {
                self.dragging = state == ElementState::Pressed;
                if !self.dragging { self.last_cursor = None; }
            }
            WindowEvent::CursorMoved { position, .. } => {
                if self.dragging {
                    if let Some((lx, ly)) = self.last_cursor {
                        self.cam.yaw_deg -= (position.x - lx) as f32 * 0.35;
                        self.cam.pitch_deg = (self.cam.pitch_deg + (position.y - ly) as f32 * 0.30).clamp(4.0, 82.0);
                    }
                    self.last_cursor = Some((position.x, position.y));
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let dy = match delta { MouseScrollDelta::LineDelta(_, y) => y * 24.0, MouseScrollDelta::PixelDelta(p) => p.y as f32 * 0.4 };
                self.cam.dist = (self.cam.dist - dy).clamp(110.0, 950.0);
            }
            WindowEvent::KeyboardInput { event, .. } if event.state == ElementState::Pressed => {
                if let PhysicalKey::Code(code) = event.physical_key {
                    match code {
                        KeyCode::Escape => event_loop.exit(),
                        KeyCode::Space => self.playing = !self.playing,
                        KeyCode::ArrowLeft => self.time_s = (self.time_s - 0.25).rem_euclid(self.manifest.duration_s),
                        KeyCode::ArrowRight => self.time_s = (self.time_s + 0.25).rem_euclid(self.manifest.duration_s),
                        KeyCode::BracketLeft => self.speed = (self.speed * 0.5).max(0.125),
                        KeyCode::BracketRight => self.speed = (self.speed * 2.0).min(4.0),
                        KeyCode::KeyC => self.cam = OrbitCam::from_spec(self.manifest.camera),
                        KeyCode::KeyH => self.show_hud = !self.show_hud,
                        KeyCode::KeyR => {
                            if let FxSpec::DinoDiscover { ref mut stage, .. } = self.manifest.fx {
                                *stage = *stage % 5 + 1;
                                self.reload_scene();
                            }
                        }
                        KeyCode::KeyY => {
                            if let FxSpec::DinoDiscover { ref mut shiny, .. } = self.manifest.fx {
                                *shiny = !*shiny;
                                self.reload_scene();
                            }
                        }
                        KeyCode::KeyG => {
                            let idx = SurvivorGear::ALL.iter().position(|&g| g == self.manifest.survivor.gear).unwrap_or(0);
                            self.manifest.survivor.gear = SurvivorGear::ALL[(idx + 1) % SurvivorGear::ALL.len()];
                            self.reload_scene();
                        }
                        KeyCode::Digit1 => { self.manifest.spot = SpotPreset::Beach; self.reload_scene(); }
                        KeyCode::Digit2 => { self.manifest.spot = SpotPreset::Jungle; self.reload_scene(); }
                        KeyCode::Digit3 => { self.manifest.spot = SpotPreset::Redwood; self.reload_scene(); }
                        KeyCode::Digit4 => { self.manifest.spot = SpotPreset::Cave; self.reload_scene(); }
                        KeyCode::KeyS => {
                            if let Some(r) = &self.renderer {
                                let _ = r.readback_image().write_png(Path::new("target/studio-shot.png"));
                            }
                        }
                        _ => {}
                    }
                }
            }
            WindowEvent::RedrawRequested => {
                let now = Instant::now();
                let dt = (now - self.last_frame).as_secs_f32().min(0.1);
                self.last_frame = now;
                if self.playing { self.time_s = (self.time_s + dt * self.speed).rem_euclid(self.manifest.duration_s); }
                let p = (self.time_s / self.manifest.duration_s.max(0.1)).clamp(0.0, 1.0);
                let cfg = self.cfg();
                let fx = eval_dodo_discover(&cfg, p, self.time_s);
                if let (Some(r), Some(assets), Some(surface)) = (&mut self.renderer, &self.assets, &self.surface) {
                    let stats = r.render_frame(assets, &self.manifest, &self.cam, &fx, self.show_hud);
                    if let wgpu::CurrentSurfaceTexture::Success(frame) | wgpu::CurrentSurfaceTexture::Suboptimal(frame) = surface.get_current_texture() {
                        let mut enc = r.device.create_command_encoder(&Default::default());
                        enc.copy_texture_to_texture(r.out_tex_copy_src(), frame.texture.as_image_copy(), wgpu::Extent3d { width: r.width.min(frame.texture.width()), height: r.height.min(frame.texture.height()), depth_or_array_layers: 1 });
                        r.queue.submit(Some(enc.finish()));
                        r.queue.present(frame);
                    }
                    if let Some(w) = &self.window {
                        w.set_title(&format!("OpenARK Mod Studio | {} | {:.1}x | {:.1} ms ({:.0} FPS) | Space/Arrows/[/]/1-4/G/R/Y/H/S", self.manifest.name, self.speed, stats.cpu_ms + stats.gpu_ms, stats.fps_est));
                    }
                }
                if let Some(w) = &self.window { w.request_redraw(); }
            }
            _ => {}
        }
    }
}
