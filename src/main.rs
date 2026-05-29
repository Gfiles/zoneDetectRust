use eframe::{egui, App};
use image::DynamicImage;
use nokhwa::Camera;
use nokhwa::pixel_format::RgbFormat;
use nokhwa::utils::{
    CameraFormat, CameraIndex, CameraInfo, ControlValueDescription, ControlValueSetter,
    FrameFormat, KnownCameraControl, KnownCameraControlFlag, RequestedFormat, RequestedFormatType,
    Resolution,
};
use rosc::{OscMessage, OscPacket, OscType};
use serde::{Deserialize, Serialize};
use std::net::UdpSocket;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::sync::OnceLock;
use std::thread;
use std::time::Instant;
use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::TrayIcon;

#[derive(Serialize, Deserialize)]
struct SavedControl {
    name: String,
    value: i64,
    auto: bool,
}

#[derive(Serialize, Deserialize)]
struct SavedSettings {
    camera_index: u32,
    resolution_width: u32,
    resolution_height: u32,
    controls: Vec<SavedControl>,
    zone_x: f32,
    zone_y: f32,
    zone_w: f32,
    zone_h: f32,
    zone_threshold: f32,
    osc_ip: String,
    osc_port: u16,
    osc_cooldown_ms: u64,
    osc_address: String,
    hide_on_start: bool,
}

fn settings_path() -> PathBuf {
    let mut path = std::env::current_exe().unwrap_or_default();
    path.pop();
    path.push("settings.toml");
    path
}

fn save_settings(settings: &SavedSettings) {
    let toml_str = toml::to_string_pretty(settings).unwrap_or_default();
    let path = settings_path();
    let _ = std::fs::write(&path, toml_str);
    eprintln!("Settings saved to {:?}", path);
}

fn load_settings() -> Option<SavedSettings> {
    let path = settings_path();
    let content = std::fs::read_to_string(&path).ok()?;
    toml::from_str(&content).ok()
}

fn control_name(ctrl: KnownCameraControl) -> &'static str {
    match ctrl {
        KnownCameraControl::Brightness => "Brightness",
        KnownCameraControl::Contrast => "Contrast",
        KnownCameraControl::Hue => "Hue",
        KnownCameraControl::Saturation => "Saturation",
        KnownCameraControl::Sharpness => "Sharpness",
        KnownCameraControl::Gamma => "Gamma",
        KnownCameraControl::WhiteBalance => "WhiteBalance",
        KnownCameraControl::BacklightComp => "BacklightComp",
        KnownCameraControl::Gain => "Gain",
        KnownCameraControl::Pan => "Pan",
        KnownCameraControl::Tilt => "Tilt",
        KnownCameraControl::Zoom => "Zoom",
        KnownCameraControl::Exposure => "Exposure",
        KnownCameraControl::Iris => "Iris",
        KnownCameraControl::Focus => "Focus",
        KnownCameraControl::Other(_) => "Other",
    }
}

fn control_from_name(name: &str) -> Option<KnownCameraControl> {
    match name {
        "Brightness" => Some(KnownCameraControl::Brightness),
        "Contrast" => Some(KnownCameraControl::Contrast),
        "Hue" => Some(KnownCameraControl::Hue),
        "Saturation" => Some(KnownCameraControl::Saturation),
        "Sharpness" => Some(KnownCameraControl::Sharpness),
        "Gamma" => Some(KnownCameraControl::Gamma),
        "WhiteBalance" => Some(KnownCameraControl::WhiteBalance),
        "BacklightComp" => Some(KnownCameraControl::BacklightComp),
        "Gain" => Some(KnownCameraControl::Gain),
        "Pan" => Some(KnownCameraControl::Pan),
        "Tilt" => Some(KnownCameraControl::Tilt),
        "Zoom" => Some(KnownCameraControl::Zoom),
        "Exposure" => Some(KnownCameraControl::Exposure),
        "Iris" => Some(KnownCameraControl::Iris),
        "Focus" => Some(KnownCameraControl::Focus),
        _ => None,
    }
}

struct CamCtrlState {
    control: KnownCameraControl,
    name: String,
    int_value: i64,
    min: i64,
    max: i64,
    step: i64,
    auto: bool,
}

struct UniqueFormat {
    w: u32,
    h: u32,
    best: CameraFormat,
}

struct MotionZone {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

static EGUI_CTX: OnceLock<egui::Context> = OnceLock::new();

struct ZoneDetectApp {
    camera: Option<Camera>,
    current_frame: Option<DynamicImage>,
    cameras: Vec<CameraInfo>,
    selected_camera_idx: usize,
    unique_formats: Vec<UniqueFormat>,
    selected_format_idx: usize,
    cam_controls: Vec<CamCtrlState>,
    show_settings: bool,
    first_frame: bool,
    motion_zone: MotionZone,
    prev_zone_data: Option<Vec<u8>>,
    motion_level: f32,
    motion_detected: bool,
    editing_zone: bool,
    zone_threshold: f32,
    osc_ip: String,
    osc_port: u16,
    osc_cooldown_ms: u64,
    osc_address: String,
    last_motion_send: Option<Instant>,
    osc_log: Vec<String>,
    tray_icon: Option<TrayIcon>,
    hide_on_start: bool,
    should_exit: bool,
    settings_requested: Arc<AtomicBool>,
}

fn init_camera(dev_idx: u32) -> Option<Camera> {
    let mut camera = Camera::new(
        CameraIndex::Index(dev_idx),
        RequestedFormat::new::<RgbFormat>(RequestedFormatType::Exact(CameraFormat::new(
            Resolution::new(640, 480),
            FrameFormat::MJPEG,
            30,
        ))),
    )
    .ok()?;
    camera.open_stream().ok()?;
    Some(camera)
}

fn query_cameras() -> Vec<CameraInfo> {
    if let Some(api) = nokhwa::native_api_backend() {
        nokhwa::query(api).unwrap_or_default()
    } else {
        vec![]
    }
}

fn dedup_formats(all: Vec<CameraFormat>) -> Vec<UniqueFormat> {
    let mut unique: Vec<UniqueFormat> = Vec::new();
    for cf in all {
        let w = cf.resolution().width();
        let h = cf.resolution().height();
        let fps = cf.frame_rate();
        let is_mjpeg = cf.format() == FrameFormat::MJPEG;
        if let Some(existing) = unique.iter_mut().find(|u| u.w == w && u.h == h) {
            let cur = existing.best;
            let cur_fps = cur.frame_rate();
            let cur_mjpeg = cur.format() == FrameFormat::MJPEG;
            if fps > cur_fps || (fps == cur_fps && is_mjpeg && !cur_mjpeg) {
                existing.best = cf;
            }
        } else {
            unique.push(UniqueFormat { w, h, best: cf });
        }
    }
    unique.sort_by(|a, b| b.h.cmp(&a.h).then(b.w.cmp(&a.w)));
    unique
}

fn query_formats(camera: &mut Camera) -> Vec<UniqueFormat> {
    dedup_formats(camera.compatible_camera_formats().unwrap_or_default())
}

fn query_controls(camera: &Camera) -> Vec<CamCtrlState> {
    let Ok(controls) = camera.camera_controls() else {
        return vec![];
    };
    controls
        .iter()
        .filter(|ctrl| {
            ctrl.active()
                && !ctrl.flag().contains(&KnownCameraControlFlag::Disabled)
        })
        .filter_map(|ctrl| {
            let (int_value, min, max, step) = match ctrl.description() {
                ControlValueDescription::IntegerRange {
                    value, min, max, step, ..
                } => (*value, *min, *max, *step),
                ControlValueDescription::FloatRange {
                    value, min, max, step, ..
                } => (*value as i64, *min as i64, *max as i64, *step as i64),
                _ => return None,
            };
            let auto = ctrl
                .flag()
                .contains(&KnownCameraControlFlag::Automatic);
            Some(CamCtrlState {
                control: ctrl.control(),
                name: ctrl.name().to_string(),
                int_value,
                min,
                max,
                step: step.max(1),
                auto,
            })
        })
        .collect()
}

impl ZoneDetectApp {
    fn current_camera_index(&self) -> u32 {
        self.cameras
            .get(self.selected_camera_idx)
            .and_then(|info| match info.index() {
                CameraIndex::Index(i) => Some(*i),
                _ => None,
            })
            .unwrap_or(0)
    }

    fn switch_camera(&mut self, list_idx: usize) {
        if list_idx == self.selected_camera_idx {
            return;
        }
        self.selected_camera_idx = list_idx;
        let dev_idx = self.current_camera_index();
        let new_camera = Camera::new(
            CameraIndex::Index(dev_idx),
            RequestedFormat::new::<RgbFormat>(RequestedFormatType::Exact(CameraFormat::new(
                Resolution::new(640, 480),
                FrameFormat::MJPEG,
                30,
            ))),
        );
        match new_camera {
            Ok(mut cam) => {
                if cam.open_stream().is_ok() {
                    self.camera = Some(cam);
                    if let Some(ref mut camera) = self.camera {
                        self.unique_formats = query_formats(camera);
                        self.selected_format_idx = self
                            .unique_formats
                            .iter()
                            .position(|u| u.w == 640 && u.h == 480)
                            .unwrap_or(0);
                        self.cam_controls = query_controls(camera);
                    }
                } else {
                    eprintln!("Failed to open camera {}", dev_idx);
                }
            }
            Err(e) => {
                eprintln!("Failed to create camera {}: {e}", dev_idx);
            }
        }
    }

    fn apply_format(&mut self, idx: usize) {
        let Some(new_fmt) = self.unique_formats.get(idx).map(|u| u.best) else {
            return;
        };
        let dev_idx = self.current_camera_index();
        let new_camera = Camera::new(
            CameraIndex::Index(dev_idx),
            RequestedFormat::new::<RgbFormat>(RequestedFormatType::Exact(new_fmt)),
        );
        match new_camera {
            Ok(mut cam) => {
                if cam.open_stream().is_ok() {
                    self.camera = Some(cam);
                    if let Some(ref camera) = self.camera {
                        self.cam_controls = query_controls(camera);
                    }
                } else {
                    eprintln!("Failed to open camera with new format");
                }
            }
            Err(e) => {
                eprintln!("Failed to create camera with new format: {e}");
            }
        }
    }

    fn detect_motion(&mut self, frame: &DynamicImage) {
        let zone = &self.motion_zone;
        let gray = frame.to_luma8();
        let (fw, fh) = (gray.width() as f32, gray.height() as f32);
        let zx = (zone.x * fw) as u32;
        let zy = (zone.y * fh) as u32;
        let zw = ((zone.x + zone.w) * fw).min(fw) as u32 - zx;
        let zh = ((zone.y + zone.h) * fh).min(fh) as u32 - zy;
        if zw == 0 || zh == 0 {
            return;
        }
        let mut zone_pixels = Vec::with_capacity((zw * zh) as usize);
        for y in zy..zy + zh {
            for x in zx..zx + zw {
                zone_pixels.push(gray.get_pixel(x, y)[0]);
            }
        }
        if let Some(ref prev) = self.prev_zone_data {
            if prev.len() == zone_pixels.len() {
                let changed: u64 = prev
                    .iter()
                    .zip(&zone_pixels)
                    .map(|(a, b)| if (*a as i16 - *b as i16).unsigned_abs() > 15 {
                        1
                    } else {
                        0
                    })
                    .sum();
                self.motion_level = changed as f32 / zone_pixels.len() as f32;
                self.motion_detected = self.motion_level > self.zone_threshold;
            }
        }
        self.prev_zone_data = Some(zone_pixels);
    }

    fn save_current_settings(&self) {
        let settings = SavedSettings {
            camera_index: self.current_camera_index(),
            resolution_width: self
                .unique_formats
                .get(self.selected_format_idx)
                .map(|u| u.w)
                .unwrap_or(640),
            resolution_height: self
                .unique_formats
                .get(self.selected_format_idx)
                .map(|u| u.h)
                .unwrap_or(480),
            controls: self
                .cam_controls
                .iter()
                .map(|c| SavedControl {
                    name: control_name(c.control).to_string(),
                    value: c.int_value,
                    auto: c.auto,
                })
                .collect(),
            zone_x: self.motion_zone.x,
            zone_y: self.motion_zone.y,
            zone_w: self.motion_zone.w,
            zone_h: self.motion_zone.h,
            zone_threshold: self.zone_threshold,
            osc_ip: self.osc_ip.clone(),
            osc_port: self.osc_port,
            osc_cooldown_ms: self.osc_cooldown_ms,
            osc_address: self.osc_address.clone(),
            hide_on_start: self.hide_on_start,
        };
        save_settings(&settings);
    }

    fn send_osc(&mut self) {
        let addr = format!("{}:{}", self.osc_ip, self.osc_port);
        let msg = OscPacket::Message(OscMessage {
            addr: self.osc_address.clone(),
            args: vec![OscType::Float(self.motion_level)],
        });
        let packet = rosc::encoder::encode(&msg).ok();
        if let Some(buf) = packet {
            if let Ok(sock) = UdpSocket::bind("0.0.0.0:0") {
                let _ = sock.send_to(&buf, &addr);
            }
        }
        let now = chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f");
        let log_entry = format!("[{}] {} -> {}:{} ({:.1}%)", now, self.osc_address, self.osc_ip, self.osc_port, self.motion_level * 100.0);
        self.osc_log.insert(0, log_entry);
        if self.osc_log.len() > 100 {
            self.osc_log.truncate(100);
        }
    }

    fn init_tray_icon(settings_requested: Arc<AtomicBool>) -> Option<TrayIcon> {
        let icon = tray_icon::Icon::from_resource(1, None).ok()?;
        let tray_menu = Menu::new();
        let settings_item = MenuItem::with_id("settings", "Settings", true, None);
        let separator = PredefinedMenuItem::separator();
        let exit_item = MenuItem::with_id("exit", "Exit", true, None);
        tray_menu.append(&settings_item).ok()?;
        tray_menu.append(&separator).ok()?;
        tray_menu.append(&exit_item).ok()?;
        let tray = tray_icon::TrayIconBuilder::new()
            .with_menu(Box::new(tray_menu))
            .with_icon(icon)
            .build()
            .ok()?;

        let rx = MenuEvent::receiver().clone();
        thread::spawn(move || {
            while let Ok(event) = rx.recv() {
                match event.id.0.as_str() {
                    "exit" => std::process::exit(0),
                    "settings" => {
                        settings_requested.store(true, Ordering::SeqCst);
                        if let Some(ctx) = EGUI_CTX.get() {
                            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
                            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
                            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
                        }
                    }
                    _ => {}
                }
            }
        });

        Some(tray)
    }
}

impl Default for ZoneDetectApp {
    fn default() -> Self {
        let saved = load_settings();
        let cameras = query_cameras();
        let saved_cam_idx = saved
            .as_ref()
            .and_then(|s| {
                cameras
                    .iter()
                    .position(|c| match c.index() {
                        CameraIndex::Index(i) => *i == s.camera_index,
                        _ => false,
                    })
            })
            .unwrap_or(0);
        let mut camera = init_camera(
            cameras
                .get(saved_cam_idx)
                .and_then(|info| match info.index() {
                    CameraIndex::Index(i) => Some(*i),
                    _ => None,
                })
                .unwrap_or(0),
        );
        let unique_formats = camera
            .as_mut()
            .map(|c| query_formats(c))
            .unwrap_or_default();
        let selected_format_idx = saved
            .as_ref()
            .and_then(|s| {
                unique_formats
                    .iter()
                    .position(|u| u.w == s.resolution_width && u.h == s.resolution_height)
            })
            .or_else(|| {
                unique_formats
                    .iter()
                    .position(|u| u.w == 640 && u.h == 480)
            })
            .unwrap_or(0);
        let cam_controls = camera
            .as_ref()
            .map(|c| query_controls(c))
            .unwrap_or_default();

        let mut app = Self {
            camera,
            current_frame: None,
            cameras,
            selected_camera_idx: saved_cam_idx,
            unique_formats,
            selected_format_idx,
            cam_controls,
            show_settings: false,
            first_frame: true,
            motion_zone: MotionZone {
                x: saved.as_ref().map(|s| s.zone_x).unwrap_or(0.25),
                y: saved.as_ref().map(|s| s.zone_y).unwrap_or(0.25),
                w: saved.as_ref().map(|s| s.zone_w).unwrap_or(0.5),
                h: saved.as_ref().map(|s| s.zone_h).unwrap_or(0.5),
            },
            prev_zone_data: None,
            motion_level: 0.0,
            motion_detected: false,
            editing_zone: false,
            zone_threshold: saved.as_ref().map(|s| s.zone_threshold).unwrap_or(0.02),
            osc_ip: saved.as_ref().map(|s| s.osc_ip.clone()).unwrap_or_else(|| "127.0.0.1".to_string()),
            osc_port: saved.as_ref().map(|s| s.osc_port).unwrap_or(9000),
            osc_cooldown_ms: saved.as_ref().map(|s| s.osc_cooldown_ms).unwrap_or(1000),
            osc_address: saved.as_ref().map(|s| s.osc_address.clone()).unwrap_or_else(|| "/motion".to_string()),
            last_motion_send: None,
            osc_log: Vec::new(),
            tray_icon: None,
            hide_on_start: saved.as_ref().map(|s| s.hide_on_start).unwrap_or(false),
            should_exit: false,
            settings_requested: Arc::new(AtomicBool::new(false)),
        };

        let settings_flag = app.settings_requested.clone();
        app.tray_icon = Self::init_tray_icon(settings_flag);

        // Apply saved controls
        if let Some(ref saved) = saved {
            if app.camera.is_some() {
                for saved_ctrl in &saved.controls {
                    let Some(control) = control_from_name(&saved_ctrl.name) else {
                        continue;
                    };
                    if let Some(state) = app
                        .cam_controls
                        .iter_mut()
                        .find(|s| s.control == control)
                    {
                        state.int_value = saved_ctrl.value;
                        state.auto = saved_ctrl.auto;
                        if let Some(ref mut cam) = app.camera {
                            let _ = cam.set_camera_control(
                                state.control,
                                ControlValueSetter::Integer(state.int_value),
                            );
                        }
                    }
                }
            }
        }

        app
    }
}

impl App for ZoneDetectApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        EGUI_CTX.get_or_init(|| ctx.clone());

        if self.should_exit {
            std::process::exit(0);
        }

        if self.first_frame {
            let screen = ctx.input(|i| i.screen_rect);
            if screen.area() > 0.0 {
                let margin = 40.0;
                let max_w = screen.width() - margin;
                let max_h = screen.height() - margin;
                let clamped_w = 1200.0f32.min(max_w.max(800.0));
                let clamped_h = 800.0f32.min(max_h.max(600.0));
                ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::vec2(
                    clamped_w, clamped_h,
                )));
            }
            if let Some(cmd) = egui::ViewportCommand::center_on_screen(ctx) {
                ctx.send_viewport_cmd(cmd);
            }
            if self.hide_on_start {
                ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            }
            self.first_frame = false;
        }

        if self.settings_requested.swap(false, Ordering::SeqCst) {
            self.show_settings = !self.show_settings;
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(true));
            ctx.send_viewport_cmd(egui::ViewportCommand::Minimized(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::Focus);
        }

        if ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(false));
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
        }

        if let Some(ref mut camera) = self.camera {
            if let Ok(frame) = camera.frame() {
                let res = frame.resolution();
                let w = res.width();
                let h = res.height();
                let bytes = frame.buffer();
                let rgb_data = match frame.source_frame_format() {
                    FrameFormat::MJPEG => {
                        nokhwa::utils::mjpeg_to_rgb(bytes, false).ok()
                    }
                    FrameFormat::YUYV => {
                        nokhwa::utils::yuyv422_to_rgb(bytes, false).ok()
                    }
                    FrameFormat::NV12 => {
                        nokhwa::utils::nv12_to_rgb(res, bytes, false).ok()
                    }
                    FrameFormat::RAWRGB => Some(bytes.to_vec()),
                    FrameFormat::RAWBGR => {
                        let mut data = bytes.to_vec();
                        for chunk in data.chunks_exact_mut(3) {
                            chunk.swap(0, 2);
                        }
                        Some(data)
                    }
                    FrameFormat::GRAY => {
                        let data: Vec<u8> =
                            bytes.iter().flat_map(|&g| [g, g, g]).collect();
                        Some(data)
                    }
                };
                if let Some(data) = rgb_data {
                    if let Some(img) = image::RgbImage::from_raw(w, h, data) {
                        let frame = DynamicImage::from(img);
                        self.detect_motion(&frame);
                        if self.motion_detected {
                            let now = Instant::now();
                            let should_send = self.last_motion_send.map_or(true, |t| {
                                now.duration_since(t).as_millis() >= self.osc_cooldown_ms as u128
                            });
                            if should_send {
                                self.send_osc();
                                self.last_motion_send = Some(now);
                            }
                        }
                        self.current_frame = Some(frame);
                    }
                }
            }
        }

        if self.camera.is_none() && self.current_frame.is_none() {
            self.current_frame = Some(create_mock_frame());
        }

        // --- Toolbar ---
        egui::TopBottomPanel::top("toolbar").show(ctx, |ui| {
            ui.horizontal(|ui| {
                if ui
                    .selectable_label(self.show_settings, "⚙ Settings")
                    .clicked()
                {
                    self.show_settings = !self.show_settings;
                }
                ui.separator();
                let color = if self.motion_detected {
                    egui::Color32::RED
                } else {
                    egui::Color32::GREEN
                };
                ui.colored_label(color, "●");
                ui.label(format!(
                    "Motion: {:.1}%",
                    self.motion_level * 100.0
                ));
            });
        });

        // --- Settings side panel ---
        if self.show_settings {
            egui::SidePanel::right("settings_panel")
                .resizable(true)
                .default_width(280.0)
                .show(ctx, |ui| {
                    egui::ScrollArea::vertical().show(ui, |ui| {
                        ui.heading("Camera Settings");
                        ui.separator();

                        if self.cameras.len() > 1 {
                            ui.label("Camera");
                            let mut cam_changed = false;
                            egui::ComboBox::from_id_source("camera_selector")
                                .selected_text(
                                    self.cameras
                                        .get(self.selected_camera_idx)
                                        .map(|c| c.human_name())
                                        .unwrap_or_else(|| "Unknown".to_string()),
                                )
                                .show_ui(ui, |ui| {
                                    for (i, cam) in self.cameras.iter().enumerate() {
                                        if ui
                                            .selectable_value(
                                                &mut self.selected_camera_idx,
                                                i,
                                                cam.human_name(),
                                            )
                                            .clicked()
                                        {
                                            cam_changed = true;
                                        }
                                    }
                                });
                            if cam_changed {
                                self.switch_camera(self.selected_camera_idx);
                            }
                            ui.separator();
                        }

                        if self.unique_formats.is_empty() {
                            ui.label("No formats available");
                        } else {
                            ui.label("Resolution");
                            let mut changed = false;
                            egui::ComboBox::from_id_source("format_selector")
                                .selected_text(
                                    (self.selected_format_idx < self.unique_formats.len()).then(
                                        || {
                                            format!(
                                                "{}x{}",
                                                self.unique_formats[self.selected_format_idx].w,
                                                self.unique_formats[self.selected_format_idx].h,
                                            )
                                        },
                                    ).unwrap_or_default(),
                                )
                                .show_ui(ui, |ui| {
                                    for (i, u) in self.unique_formats.iter().enumerate() {
                                        let label = format!("{}x{}", u.w, u.h);
                                        if ui
                                            .selectable_value(
                                                &mut self.selected_format_idx,
                                                i,
                                                label,
                                            )
                                            .clicked()
                                        {
                                            changed = true;
                                        }
                                    }
                                });
                            if changed {
                                self.apply_format(self.selected_format_idx);
                            }
                        }

                        ui.separator();
                        ui.label("Controls");
                        if self.cam_controls.is_empty() {
                            ui.label("No adjustable controls");
                        }
                        for state in &mut self.cam_controls {
                            ui.horizontal(|ui| {
                                ui.add(
                                    egui::Slider::new(
                                        &mut state.int_value,
                                        state.min..=state.max,
                                    )
                                    .text(&state.name)
                                    .step_by(state.step as f64),
                                );
                            });
                            if let Some(ref mut cam) = self.camera {
                                let setter = ControlValueSetter::Integer(state.int_value);
                                let _ = cam.set_camera_control(state.control, setter);
                            }
                            let prev = state.auto;
                            ui.checkbox(&mut state.auto, "Auto");
                            if state.auto != prev {
                                if let Some(ref mut cam) = self.camera {
                                    if let Ok(c) = cam.camera_control(state.control) {
                                        let _ = cam.set_camera_control(state.control, c.value());
                                    }
                                }
                            }
                        }

                        ui.separator();
                        ui.label("Motion Zone");
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::Slider::new(&mut self.motion_zone.x, 0.0..=0.9)
                                    .text("X")
                                    .step_by(0.01),
                            );
                            ui.add(
                                egui::Slider::new(&mut self.motion_zone.y, 0.0..=0.9)
                                    .text("Y")
                                    .step_by(0.01),
                            );
                        });
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::Slider::new(&mut self.motion_zone.w, 0.05..=1.0)
                                    .text("Width")
                                    .step_by(0.01),
                            );
                            ui.add(
                                egui::Slider::new(&mut self.motion_zone.h, 0.05..=1.0)
                                    .text("Height")
                                    .step_by(0.01),
                            );
                        });
                        ui.add(
                            egui::Slider::new(&mut self.zone_threshold, 0.001..=0.5)
                                .text("Threshold")
                                .step_by(0.001),
                        );
                        ui.checkbox(&mut self.editing_zone, "Edit Zone on Feed");

                        ui.separator();
                        ui.label("OSC Output");
                        ui.add(
                            egui::TextEdit::singleline(&mut self.osc_address)
                                .desired_width(200.0)
                                .hint_text("/motion"),
                        );
                        ui.horizontal(|ui| {
                            ui.add(
                                egui::TextEdit::singleline(&mut self.osc_ip)
                                    .desired_width(120.0),
                            );
                            ui.label(":");
                            let mut port_str = self.osc_port.to_string();
                            if ui
                                .add(
                                    egui::TextEdit::singleline(&mut port_str)
                                        .desired_width(50.0),
                                )
                                .lost_focus()
                            {
                                self.osc_port = port_str.parse().unwrap_or(self.osc_port);
                            }
                        });
                        ui.add(
                            egui::Slider::new(&mut self.osc_cooldown_ms, 100..=10000)
                                .text("Cooldown (ms)")
                                .step_by(100.0),
                        );

                        ui.separator();
                        ui.checkbox(&mut self.hide_on_start, "Hide on Start");

                        ui.separator();
                        if ui.button("💾 Save Settings").clicked() {
                            self.save_current_settings();
                        }
                    });
                });
        }

        // --- Main feed ---
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.heading("Webcam Feed Processing (kornia/egui)");

            if let Some(frame) = &self.current_frame {
                let image_data = frame.to_rgba8();
                let size = [image_data.width() as usize, image_data.height() as usize];
                let color_image =
                    egui::ColorImage::from_rgba_unmultiplied(size, &image_data.as_raw());
                let texture_handle =
                    ctx.load_texture("webcam-feed", color_image, egui::TextureOptions::default());

                ui.separator();
                ui.label("Live Feed:");

                let desired_size = egui::vec2(
                    ui.available_width().min(800.0),
                    ui.available_height().min(600.0),
                );
                let img_size = egui::Vec2::new(
                    image_data.width() as f32,
                    image_data.height() as f32,
                );
                let scale = (desired_size.x / img_size.x).min(desired_size.y / img_size.y).min(2.0);
                let scaled_size = img_size * scale;
                let uv = egui::Rect::from_min_max(egui::pos2(0.0, 0.0), egui::pos2(1.0, 1.0));

                let img_response = ui.add(
                    egui::Image::from_texture(&texture_handle)
                        .fit_to_exact_size(scaled_size)
                        .uv(uv),
                );
                let img_rect = img_response.rect;

                // Zone overlay
                let z = &self.motion_zone;
                let zone_rect = egui::Rect::from_min_size(
                    egui::pos2(
                        img_rect.left() + z.x * img_rect.width(),
                        img_rect.top() + z.y * img_rect.height(),
                    ),
                    egui::vec2(z.w * img_rect.width(), z.h * img_rect.height()),
                );
                let zone_color = if self.motion_detected {
                    egui::Color32::from_rgba_premultiplied(200, 30, 30, 180)
                } else {
                    egui::Color32::from_rgba_premultiplied(30, 200, 30, 180)
                };
                let painter = ui.painter();
                painter.rect_filled(zone_rect, 0.0, egui::Color32::from_black_alpha(25));
                painter.rect_stroke(zone_rect, 0.0, egui::Stroke::new(2.0, zone_color));

                // Interactive zone editing
                if self.editing_zone && ctx.input(|i| i.pointer.primary_down()) {
                    if let Some(pos) = ctx.pointer_interact_pos() {
                        if img_rect.contains(pos) {
                            let rel_x = (pos.x - img_rect.left()) / img_rect.width();
                            let rel_y = (pos.y - img_rect.top()) / img_rect.height();
                            let half_w = self.motion_zone.w / 2.0;
                            let half_h = self.motion_zone.h / 2.0;
                            self.motion_zone.x = (rel_x - half_w).clamp(0.0, 1.0 - self.motion_zone.w);
                            self.motion_zone.y = (rel_y - half_h).clamp(0.0, 1.0 - self.motion_zone.h);
                        }
                    }
                }
            } else {
                ui.separator();
                ui.label("Waiting for frame feed...");
            }
        });

        // --- OSC output log ---
        egui::TopBottomPanel::bottom("osc_log").show(ctx, |ui| {
            ui.label("OSC Output Log:");
            egui::ScrollArea::vertical()
                .max_height(120.0)
                .show(ui, |ui| {
                    for entry in &self.osc_log {
                        ui.label(entry);
                    }
                });
        });

        ctx.request_repaint_after(std::time::Duration::from_millis(33));
    }
}

fn create_mock_frame() -> DynamicImage {
    use image::RgbImage;
    use std::time::{SystemTime, UNIX_EPOCH};

    let width = 640;
    let height = 480;
    let mut img = RgbImage::new(width, height);

    let elapsed_seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();

    for y in 0..height {
        for x in 0..width {
            let r = ((x as u64 + elapsed_seconds * 2) % 256) as u8;
            let g = ((y as u64 + elapsed_seconds * 3) % 256) as u8;
            let b = 255u8 - ((x as u64 + y as u64) % 256) as u8;
            img.put_pixel(x, y, image::Rgb([r, g, b]));
        }
    }
    DynamicImage::from(img)
}

fn main() -> Result<(), eframe::Error> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1200.0, 800.0])
            .with_min_inner_size([800.0, 600.0]),
        ..Default::default()
    };

    eframe::run_native(
        "Webcam Feed Zone Detector",
        options,
        Box::new(|_creation_context| Box::new(ZoneDetectApp::default())),
    )
}
