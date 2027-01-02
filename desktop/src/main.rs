#![cfg_attr(windows, windows_subsystem = "windows")]
mod audio;
mod convert;
mod mkv;
mod recorder;
use eframe::egui;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const AUDIO: [&str; 4] = ["No audio", "Microphone only", "System audio only", "Microphone + system"];
const SIZES: [(&str, u32); 5] = [("360p", 360), ("480p", 480), ("720p", 720), ("1080p", 1080), ("Native", 0)];
const QUALITY: [(&str, f64); 3] = [("Low", 0.05), ("Medium", 0.1), ("High", 0.18)];
const RATES: [u32; 4] = [15, 24, 30, 60];
const FORMATS: [&str; 2] = ["mp4", "mkv"];

struct Recording { name: String, live: recorder::Recorder, paused: bool }

struct App {
    audio: usize, size: usize, quality: usize, fps: usize, format: usize,
    folder: PathBuf, rec: Option<Recording>, status: String,
}

impl App {
    fn start(&mut self) {
        let secs = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let name = format!("rec_{secs}");
        let path = self.folder.join(format!("{name}.mp4"));
        let (mic, internal) = (self.audio == 1 || self.audio == 3, self.audio >= 2);
        match recorder::Recorder::start(&path, mic, internal, SIZES[self.size].1, RATES[self.fps], QUALITY[self.quality].1) {
            Ok(live) => {
                self.rec = Some(Recording { name, live, paused: false });
                self.status = "Recording".into();
            }
            Err(e) => self.status = format!("Could not start: {e}"),
        }
    }

    /// Finishes the MP4, then repackages it if MKV was chosen.
    fn stop(&mut self) {
        let Some(rec) = self.rec.take() else { return };
        let mp4 = self.folder.join(format!("{}.mp4", rec.name));
        if let Err(e) = rec.live.stop() {
            self.status = format!("Saving failed: {e}");
            return;
        }
        self.status = if self.format == 0 {
            format!("Saved {}", mp4.display())
        } else {
            let mkv = mp4.with_extension("mkv");
            match convert::mp4_to_mkv(&mp4, &mkv) {
                Ok(()) => { let _ = std::fs::remove_file(&mp4); format!("Saved {}", mkv.display()) }
                Err(e) => format!("MKV failed ({e}). The MP4 was kept."),
            }
        };
    }
}

fn pick(ui: &mut egui::Ui, label: &str, value: &mut usize, items: &[String]) {
    egui::ComboBox::from_label(label).selected_text(&items[*value]).show_ui(ui, |ui| {
        for (i, item) in items.iter().enumerate() { ui.selectable_value(value, i, item); }
    });
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _: &mut eframe::Frame) {
        ctx.request_repaint_after(Duration::from_millis(500));
        if let Some(e) = self.rec.as_ref().and_then(|r| r.live.error()) {
            self.stop();
            self.status = format!("Recording stopped: {e}");
        }
        egui::CentralPanel::default().show(ctx, |ui| {
            let text = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
            ui.add_enabled_ui(self.rec.is_none(), |ui| {
                pick(ui, "Audio", &mut self.audio, &text(&AUDIO));
                pick(ui, "Resolution", &mut self.size, &text(&SIZES.map(|s| s.0)));
                pick(ui, "Quality", &mut self.quality, &text(&QUALITY.map(|q| q.0)));
                pick(ui, "Frame rate", &mut self.fps, &RATES.map(|r| format!("{r} fps")));
                pick(ui, "Format", &mut self.format, &text(&FORMATS));
                if ui.button(format!("Save to: {}", self.folder.display())).clicked() {
                    if let Some(f) = rfd::FileDialog::new().pick_folder() { self.folder = f; }
                }
            });
            ui.separator();
            match self.rec.as_ref().map(|r| r.paused) {
                None => if ui.button("Start recording").clicked() { self.start(); },
                Some(paused) => {
                    if ui.button(if paused { "Resume" } else { "Pause" }).clicked() {
                        if let Some(r) = self.rec.as_mut() {
                            r.paused = r.live.toggle_pause();
                            self.status = if r.paused { "Paused" } else { "Recording" }.into();
                        }
                    }
                    if ui.button("Stop").clicked() { self.stop(); }
                }
            }
            ui.label(&self.status);
        });
    }

    fn on_exit(&mut self, _: Option<&eframe::glow::Context>) { self.stop(); }
}

fn main() -> eframe::Result {
    let folder = dirs::video_dir().unwrap_or_else(|| ".".into());
    let app = App { audio: 0, size: 3, quality: 1, fps: 2, format: 0, 
        folder, rec: None, status: String::new() };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([420.0, 330.0]),
        ..Default::default()
    };
    eframe::run_native("OpenCapture", options, Box::new(|_| Ok(Box::new(app))))
}
