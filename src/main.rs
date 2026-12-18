#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod dsp;

use dsp::{MODES, SR};
use eframe::egui;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::OnceLock;

const BG: egui::Color32 = egui::Color32::from_rgb(0x11, 0x19, 0x24);
const CARD: egui::Color32 = egui::Color32::from_rgb(0x20, 0x30, 0x44);
const MINT: egui::Color32 = egui::Color32::from_rgb(0x64, 0xe3, 0xc2);

fn ffmpeg() -> Result<PathBuf, String> {
    static FOUND: OnceLock<Option<PathBuf>> = OnceLock::new();
    FOUND
        .get_or_init(|| {
            let mut cands: Vec<PathBuf> = Vec::new();
            if let Ok(exe) = std::env::current_exe() {
                if let Some(dir) = exe.parent() {
                    cands.push(dir.join(if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" }));
                }
            }
            cands.push(PathBuf::from(if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" }));
            cands.into_iter().find(|c| {
                let mut cmd = Command::new(c);
                cmd.arg("-version")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                #[cfg(windows)]
                {
                    use std::os::windows::process::CommandExt;
                    cmd.creation_flags(0x08000000);
                }
                cmd.status().map(|s| s.success()).unwrap_or(false)
            })
        })
        .clone()
        .ok_or_else(|| "Не найден ffmpeg: положи ffmpeg.exe рядом с программой или в PATH".to_string())
}

fn ff(args: &[&OsStr], data: Option<Vec<u8>>) -> Result<Vec<u8>, String> {
    let exe = ffmpeg()?;
    let mut cmd = Command::new(exe);
    cmd.arg("-v")
        .arg("error")
        .arg("-nostdin")
        .args(args)
        .stdin(if data.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let mut child = cmd.spawn().map_err(|e| e.to_string())?;
    if let Some(d) = data {
        let mut stdin = child.stdin.take().unwrap();
        std::thread::spawn(move || {
            use std::io::Write;
            let _ = stdin.write_all(&d);
        });
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(err.chars().take(400).collect());
    }
    Ok(out.stdout)
}

fn read(path: &Path) -> Result<Vec<f64>, String> {
    let out = ff(
        &[
            OsStr::new("-i"),
            path.as_os_str(),
            OsStr::new("-map"),
            OsStr::new("0:a:0"),
            OsStr::new("-ac"),
            OsStr::new("1"),
            OsStr::new("-ar"),
            OsStr::new("44100"),
            OsStr::new("-f"),
            OsStr::new("f32le"),
            OsStr::new("-"),
        ],
        None,
    )?;
    let x: Vec<f32> = out
        .chunks_exact(4)
        .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
        .collect();
    let peak = x.iter().fold(0.0f32, |m, v| m.max(v.abs()));
    if x.len() < SR / 10 || x.iter().any(|v| !v.is_finite()) || peak < 1e-7 {
        return Err("Нет звука или файл короче 0,1 с".into());
    }
    Ok(x.into_iter().map(|v| v as f64).collect())
}

fn save(path: &Path, y: &[f64]) -> Result<(), String> {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();
    if ext != "wav" && ext != "mp3" {
        return Err("Выбери WAV или MP3".into());
    }
    let dir = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let tmp = dir.join(format!(".bm-{}-{}.{}", std::process::id(), nanos, ext));
    let res = (|| -> Result<(), String> {
        if ext == "mp3" {
            let data: Vec<u8> = y
                .iter()
                .flat_map(|v| (*v as f32).to_le_bytes())
                .collect();
            ff(
                &[
                    OsStr::new("-y"),
                    OsStr::new("-f"),
                    OsStr::new("f32le"),
                    OsStr::new("-ar"),
                    OsStr::new("44100"),
                    OsStr::new("-ac"),
                    OsStr::new("1"),
                    OsStr::new("-i"),
                    OsStr::new("pipe:0"),
                    OsStr::new("-c:a"),
                    OsStr::new("libmp3lame"),
                    OsStr::new("-b:a"),
                    OsStr::new("192k"),
                    tmp.as_os_str(),
                ],
                Some(data),
            )?;
        } else {
            std::fs::write(&tmp, dsp::wav_bytes(y)).map_err(|e| e.to_string())?;
        }
        std::fs::rename(&tmp, path).map_err(|e| e.to_string())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

struct Player {
    _stream: rodio::OutputStream,
    _sink: rodio::Sink,
}

fn play(y: Vec<f64>) -> Result<Player, String> {
    let (stream, handle) = rodio::OutputStream::try_default().map_err(|e| e.to_string())?;
    let sink = rodio::Sink::try_new(&handle).map_err(|e| e.to_string())?;
    let samples: Vec<f32> = y.into_iter().map(|v| v as f32).collect();
    sink.append(rodio::buffer::SamplesBuffer::new(1, SR as u32, samples));
    sink.play();
    Ok(Player { _stream: stream, _sink: sink })
}

enum Event {
    Msg(String),
    Play(String, Vec<f64>),
    Err(String),
}

struct App {
    paths: [Option<PathBuf>; 2],
    labels: [String; 2],
    level: f32,
    rev: bool,
    clean: bool,
    offset: String,
    status: String,
    status_err: bool,
    busy: bool,
    tx: Sender<Event>,
    rx: Receiver<Event>,
    player: Option<Player>,
}

impl App {
    fn new(cc: &eframe::CreationContext<'_>) -> Self {
        let mut v = egui::Visuals::dark();
        v.panel_fill = BG;
        v.override_text_color = Some(egui::Color32::from_rgb(0xe6, 0xe8, 0xec));
        v.widgets.inactive.bg_fill = CARD;
        v.widgets.hovered.bg_fill = egui::Color32::from_rgb(0x2b, 0x40, 0x5a);
        v.widgets.active.bg_fill = MINT;
        v.selection.bg_fill = egui::Color32::from_rgb(0x2f, 0x5a, 0x55);
        cc.egui_ctx.set_visuals(v);
        let (tx, rx) = channel();
        Self {
            paths: [None, None],
            labels: ["Файл не выбран".into(), "Файл не выбран".into()],
            level: -30.0,
            rev: false,
            clean: true,
            offset: "0".into(),
            status: "Выбери две записи. Обработка идёт локально.".into(),
            status_err: false,
            busy: false,
            tx,
            rx,
            player: None,
        }
    }

    fn stop(&mut self) {
        self.player = None;
    }

    fn choose(&mut self, i: usize) {
        let title = ["Выбери голос", "Выбери фон"][i];
        if let Some(p) = rfd::FileDialog::new().set_title(title).pick_file() {
            self.stop();
            let name = p
                .file_name()
                .map(|n| n.to_string_lossy().chars().rev().take(44).collect::<String>().chars().rev().collect())
                .unwrap_or_default();
            self.labels[i] = name;
            self.paths[i] = Some(p);
        }
    }

    fn set_status(&mut self, text: impl Into<String>) {
        self.status = text.into();
        self.status_err = false;
    }

    fn action(&mut self, mode: &'static str, ctx: &egui::Context) {
        if self.busy {
            return;
        }
        let (Some(v), Some(n)) = (self.paths[0].clone(), self.paths[1].clone()) else {
            self.set_status("Сначала выбери оба файла.");
            return;
        };
        let off = match self.offset.replace(',', ".").parse::<f64>() {
            Ok(o) => o,
            Err(_) => {
                self.set_status("Отступ задаётся в секундах.");
                return;
            }
        };
        let mut dest: Option<PathBuf> = None;
        if mode == "save" {
            let Some(mut d) = rfd::FileDialog::new()
                .set_file_name("Mix.wav")
                .add_filter("WAV", &["wav"])
                .add_filter("MP3", &["mp3"])
                .save_file()
            else {
                return;
            };
            if d.extension().is_none() {
                d.set_extension("wav");
            }
            if [&v, &n].iter().any(|src| {
                src.canonicalize().ok() == d.canonicalize().ok() && d.canonicalize().is_ok()
            }) {
                self.set_status("Дай результату новое имя.");
                return;
            }
            dest = Some(d);
        } else if mode == "all" {
            let Some(dir) = rfd::FileDialog::new().pick_folder() else {
                return;
            };
            dest = Some(dir);
        }
        self.stop();
        self.busy = true;
        self.set_status("Обработка…");
        let db = -self.level as f64;
        let rev = self.rev;
        let clean = self.clean;
        let tx = self.tx.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let ev = (|| -> Result<Event, String> {
                let voice = read(&v)?;
                let background = read(&n)?;
                let (b, pos) = dsp::prepare(&voice, &background, off, clean)?;
                let len = b.len();
                let wet = dsp::place(&dsp::room(&voice), len, pos);
                let voice = dsp::place(&voice, len, pos);
                let wet = |r: bool| if r { wet.as_slice() } else { &[][..] };
                match mode {
                    "all" => {
                        let folder = unique_folder(dest.unwrap());
                        std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
                        for (name, d, r) in MODES {
                            let y = dsp::mix(&voice, &b, d as f64, wet(r));
                            save(&folder.join(format!("{name}.wav")), &y)?;
                        }
                        Ok(Event::Msg(format!("Готово • {}", folder.display())))
                    }
                    "save" => {
                        let dest = dest.unwrap();
                        let y = dsp::mix(&voice, &b, db, wet(rev));
                        save(&dest, &y)?;
                        Ok(Event::Msg(format!("Сохранено • {}", dest.display())))
                    }
                    _ => {
                        let y = dsp::mix(&voice, &b, db, wet(rev));
                        let msg = format!("Прослушивание • {:.2} с", y.len() as f64 / SR as f64);
                        Ok(Event::Play(msg, y))
                    }
                }
            })()
            .unwrap_or_else(Event::Err);
            let _ = tx.send(ev);
            ctx.request_repaint();
        });
    }

    fn poll(&mut self) {
        while let Ok(ev) = self.rx.try_recv() {
            self.busy = false;
            match ev {
                Event::Msg(m) => self.set_status(m),
                Event::Err(m) => {
                    self.status = m;
                    self.status_err = true;
                }
                Event::Play(m, y) => match play(y) {
                    Ok(p) => {
                        self.player = Some(p);
                        self.set_status(m);
                    }
                    Err(e) => {
                        self.status = e;
                        self.status_err = true;
                    }
                },
            }
        }
    }
}

fn unique_folder(base: PathBuf) -> PathBuf {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let mut p = base.join(format!("Mix_{secs}"));
    let mut i = 1;
    while p.exists() {
        p = base.join(format!("Mix_{secs}_{i}"));
        i += 1;
    }
    p
}

impl eframe::App for App {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll();
        egui::CentralPanel::default().show(ctx, |ui| {
            ui.add_space(14.0);
            ui.horizontal(|ui| {
                ui.label(egui::RichText::new("BACKGROUND  /  MIXER").size(26.0).color(MINT));
            });
            ui.add_space(6.0);

            for (i, name) in ["01   Голос", "02   Фон"].into_iter().enumerate() {
                ui.add_space(4.0);
                ui.horizontal(|ui| {
                    let btn_w = 130.0;
                    let label = egui::RichText::new(&self.labels[i]).size(13.0).color(egui::Color32::from_rgb(0xcb, 0xd5, 0xe1));
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        ui.label(label);
                        ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            if ui.add_sized([btn_w, 34.0], card_button(name)).clicked() {
                                self.choose(i);
                            }
                        });
                    });
                });
            }

            ui.add_space(4.0);
            ui.horizontal(|ui| {
                let w = (ui.available_width() - 24.0) / 4.0;
                for (name, d, r) in MODES {
                    if ui
                        .add_sized([w, 34.0], card_button(&format!("{name}  −{d}")))
                        .clicked()
                    {
                        self.level = -(d as f32);
                        self.rev = r;
                    }
                }
            });

            ui.add_space(8.0);
            ui.label(egui::RichText::new("Фон относительно активной речи, дБ").size(14.0).color(MINT));
            ui.add_space(2.0);
            ui.spacing_mut().slider_width = (ui.available_width() - 70.0).max(100.0);
            ui.add(egui::Slider::new(&mut self.level, -55.0..=-5.0).show_value(true));

            ui.add_space(4.0);
            ui.horizontal(|ui| {
                ui.checkbox(&mut self.rev, "Акустика комнаты");
                ui.add_space(8.0);
                ui.checkbox(&mut self.clean, "Приглушить всплески фона");
            });

            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.label("Пропустить в начале фона, с   ");
                ui.add(egui::TextEdit::singleline(&mut self.offset).desired_width(70.0));
            });

            ui.add_space(6.0);
            ui.horizontal(|ui| {
                let n = 3.0;
                let w = (ui.available_width() - 16.0) / n;
                if ui.add_sized([w, 38.0], card_button("▶  Слушать")).clicked() {
                    self.action("play", ctx);
                }
                if ui.add_sized([w, 38.0], card_button("Стоп")).clicked() {
                    self.stop();
                }
                if ui.add_sized([w, 38.0], bright_button("Сохранить…")).clicked() {
                    self.action("save", ctx);
                }
            });

            ui.add_space(4.0);
            if ui
                .add_sized(
                    [ui.available_width(), 34.0],
                    card_button("Экспорт всех четырёх вариантов в WAV"),
                )
                .clicked()
            {
                self.action("all", ctx);
            }

            ui.add_space(10.0);
            let color = if self.status_err {
                egui::Color32::from_rgb(0xff, 0x7b, 0x7b)
            } else {
                MINT
            };
            ui.add(
                egui::Label::new(egui::RichText::new(&self.status).size(13.0).color(color))
                    .wrap(),
            );
        });
    }
}

fn card_button(text: &str) -> egui::Button<'_> {
    egui::Button::new(egui::RichText::new(text).size(15.0).color(egui::Color32::WHITE))
        .fill(CARD)
        .corner_radius(6.0)
}

fn bright_button(text: &str) -> egui::Button<'_> {
    egui::Button::new(egui::RichText::new(text).size(15.0).color(BG))
        .fill(MINT)
        .corner_radius(6.0)
}

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([690.0, 640.0])
            .with_min_inner_size([650.0, 600.0])
            .with_title("Background Mixer"),
        ..Default::default()
    };
    eframe::run_native(
        "Background Mixer",
        options,
        Box::new(|cc| Ok(Box::new(App::new(cc)))),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_wav_and_mp3_through_ffmpeg() {
        if ffmpeg().is_err() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("bm-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let y: Vec<f64> = (0..SR).map(|i| (i as f64 * 0.06).sin() * 0.5).collect();
        let wav = dir.join("out.wav");
        let mp3 = dir.join("out.mp3");
        save(&wav, &y).unwrap();
        save(&mp3, &y).unwrap();
        let back = read(&wav).unwrap();
        assert_eq!(back.len(), SR);
        let mp3back = read(&mp3).unwrap();
        assert!(mp3back.len() > SR - 2000 && mp3back.len() < SR + 2000);
        assert!((dsp::rms(&back) - dsp::rms(&y)).abs() < 1e-4);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
