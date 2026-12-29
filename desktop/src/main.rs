#![cfg_attr(windows, windows_subsystem = "windows")]
mod audio;
use eframe::egui;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const AUDIO: [&str; 4] = ["No audio", "Microphone only", "System audio only", "Microphone + system"];
const SIZES: [(&str, u32); 5] = [("360p", 360), ("480p", 480), ("720p", 720), ("1080p", 1080), ("Native", 0)];
const QUALITY: [(&str, &str); 3] = [("Low", "30"), ("Medium", "23"), ("High", "18")];
const RATES: [u32; 4] = [15, 24, 30, 60];
const FORMATS: [&str; 2] = ["mp4", "mkv"];

/// Uses ffmpeg.exe next to the app if present, otherwise the one on PATH.
fn ffmpeg() -> Command {
    let local = std::env::current_exe().ok().map(|p| p.with_file_name("ffmpeg.exe"));
    let mut c = Command::new(local.filter(|p| p.exists()).unwrap_or("ffmpeg".into()));
    #[cfg(windows)]
    std::os::windows::process::CommandExt::creation_flags(&mut c, 0x0800_0000); // no console window
    c
}

struct Recording { name: String, parts: Vec<PathBuf>, live: Option<(Child, Option<audio::Audio>)> }

struct App {
    audio: usize, size: usize, quality: usize, fps: usize, format: usize,
    compatible: bool, folder: PathBuf, rec: Option<Recording>, status: String,
}

impl App {
    /// Starts one FFmpeg process. Each resume after a pause makes a new part.
    fn start_part(&mut self) -> Result<(), String> {
        let Some(rec) = self.rec.as_mut() else { return Ok(()) };
        let sound = match self.audio {
            0 => None,
            mode => Some(audio::start(mode != 2, mode >= 2)?),
        };
        let part = self.folder.join(format!(".{}_part{}.mkv", rec.name, rec.parts.len()));
        let fps = RATES[self.fps].to_string();
        let mut c = ffmpeg();
        c.args(["-y", "-loglevel", "error", "-thread_queue_size", "512"]);
        if self.compatible {
            c.args(["-f", "gdigrab", "-framerate", &fps, "-i", "desktop"]);
        } else {
            c.args(["-f", "lavfi", "-i", &format!("ddagrab=framerate={fps},hwdownload,format=bgra")]);
        }
        if let Some(a) = &sound {
            c.args(["-thread_queue_size", "1024", "-probesize", "32", "-analyzeduration", "0"]);
            c.args(["-f", "f32le", "-ar", "48000", "-ac", "2", "-i", &format!("tcp://127.0.0.1:{}", a.port)]);
            c.args(["-c:a", "aac", "-b:a", "160k"]);
        }
        let scale = match SIZES[self.size].1 {
            0 => "scale=trunc(iw/2)*2:trunc(ih/2)*2".to_string(),
            h => format!("scale=-2:'min({h},ih)'"),
        };
        c.args(["-vf", &scale, "-c:v", "libx264", "-preset", "veryfast", "-pix_fmt", "yuv420p"]);
        c.args(["-crf", QUALITY[self.quality].1]).arg(&part);
        let log = std::fs::File::create(self.folder.join("opencapture.log")).map_err(|e| e.to_string())?;
        let child = c.stdin(Stdio::piped()).stderr(log).spawn()
            .map_err(|e| format!("Could not run FFmpeg: {e}"))?;
        rec.parts.push(part);
        rec.live = Some((child, sound));
        Ok(())
    }

    fn end_part(&mut self) {
        let Some((mut child, _sound)) = self.rec.as_mut().and_then(|r| r.live.take()) else { return };
        if let Some(mut input) = child.stdin.take() { let _ = input.write_all(b"q"); }
        let _ = child.wait();
    }

    /// Joins the parts into the chosen format without re-encoding.
    fn stop(&mut self) {
        self.end_part();
        let Some(rec) = self.rec.take() else { return };
        let list = self.folder.join(format!(".{}.txt", rec.name));
        let text: String = rec.parts.iter().filter(|p| p.exists())
            .filter_map(|p| p.file_name()?.to_str().map(|n| format!("file '{n}'\n"))).collect();
        let out = self.folder.join(format!("{}.{}", rec.name, FORMATS[self.format]));
        let ok = std::fs::write(&list, text).is_ok()
            && ffmpeg().args(["-y", "-loglevel", "error", "-f", "concat", "-safe", "0", "-i"])
                .arg(&list).args(["-c", "copy"]).arg(&out).status().is_ok_and(|s| s.success());
        self.status = if ok {
            for p in rec.parts.iter().chain([&list]) { let _ = std::fs::remove_file(p); }
            format!("Saved {}", out.display())
        } else {
            "Saving failed. See opencapture.log; the .mkv parts are kept.".into()
        };
    }

    fn try_start(&mut self) {
        if let Err(e) = self.start_part() { self.status = e; }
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
        let died = self.rec.as_mut().and_then(|r| r.live.as_mut())
            .is_some_and(|(c, _)| !matches!(c.try_wait(), Ok(None)));
        if died {
            self.stop();
            self.status = "FFmpeg stopped. Check opencapture.log or try compatibility capture.".into();
        }
        egui::CentralPanel::default().show(ctx, |ui| {
            let text = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
            ui.add_enabled_ui(self.rec.is_none(), |ui| {
                pick(ui, "Audio", &mut self.audio, &text(&AUDIO));
                pick(ui, "Resolution", &mut self.size, &text(&SIZES.map(|s| s.0)));
                pick(ui, "Quality", &mut self.quality, &text(&QUALITY.map(|q| q.0)));
                pick(ui, "Frame rate", &mut self.fps, &RATES.map(|r| format!("{r} fps")));
                pick(ui, "Format", &mut self.format, &text(&FORMATS));
                ui.checkbox(&mut self.compatible, "Compatibility capture (slower)");
                if ui.button(format!("Save to: {}", self.folder.display())).clicked() {
                    if let Some(f) = rfd::FileDialog::new().pick_folder() { self.folder = f; }
                }
            });
            ui.separator();
            match self.rec.as_ref().map(|r| r.live.is_some()) {
                None => if ui.button("Start recording").clicked() {
                    let secs = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
                    self.rec = Some(Recording { name: format!("rec_{secs}"), parts: vec![], live: None });
                    self.status = "Recording".into();
                    self.try_start();
                    if self.rec.as_ref().is_some_and(|r| r.live.is_none()) { self.rec = None; }
                },
                Some(running) => {
                    if ui.button(if running { "Pause" } else { "Resume" }).clicked() {
                        if running { self.end_part(); self.status = "Paused".into(); }
                        else { self.status = "Recording".into(); self.try_start(); }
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
    let app = App { audio: 0, size: 3, quality: 1, fps: 2, format: 0, compatible: false,
        folder, rec: None, status: String::new() };
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default().with_inner_size([420.0, 330.0]),
        ..Default::default()
    };
    eframe::run_native("OpenCapture", options, Box::new(|_| Ok(Box::new(app))))
}
