#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod dsp;
mod voiceroom;

use dsp::{MODES, SR};
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, IconName, Selectable as _, Sizable as _,
    button::{Button, ButtonVariants as _},
    checkbox::Checkbox,
    collapsible::Collapsible,
    h_flex,
    input::{Input, InputState},
    label::Label,
    scroll::ScrollableElement as _,
    slider::{Slider, SliderEvent, SliderState, ValueMapping},
    switch::Switch,
    v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::{
    App, Bounds, Context, Entity, FontWeight, Subscription, TitlebarOptions, Window, WindowBounds,
    WindowOptions, application, assets, div, init, open_window, px, size,
};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, OnceLock};
use voiceroom::{Preset, Settings as VrSettings, Stereo};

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

fn read_channels(path: &Path, channels: u16) -> Result<Vec<f64>, String> {
    let ac = channels.to_string();
    let out = ff(
        &[
            OsStr::new("-i"),
            path.as_os_str(),
            OsStr::new("-map"),
            OsStr::new("0:a:0"),
            OsStr::new("-ac"),
            OsStr::new(&ac),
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
    let frames = x.len() / channels as usize;
    let peak = x.iter().fold(0.0f32, |m, v| m.max(v.abs()));
    if frames < SR / 10 || x.iter().any(|v| !v.is_finite()) || peak < 1e-7 {
        return Err("Нет звука или файл короче 0,1 с".into());
    }
    Ok(x.into_iter().take(frames * channels as usize).map(|v| v as f64).collect())
}

fn read(path: &Path) -> Result<Vec<f64>, String> {
    read_channels(path, 1)
}

fn read_stereo(path: &Path) -> Result<(Vec<f64>, Vec<f64>), String> {
    let x = read_channels(path, 2)?;
    let l: Vec<f64> = x.iter().step_by(2).copied().collect();
    let r: Vec<f64> = x.iter().skip(1).step_by(2).copied().collect();
    Ok((l, r))
}

fn save(path: &Path, y: &[f64]) -> Result<(), String> {
    save_channels(path, &[y])
}

fn save_stereo(path: &Path, l: &[f64], r: &[f64]) -> Result<(), String> {
    save_channels(path, &[l, r])
}

fn save_channels(path: &Path, chs: &[&[f64]]) -> Result<(), String> {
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
            let n = chs.iter().map(|c| c.len()).min().unwrap_or(0);
            let mut data = Vec::with_capacity(n * chs.len() * 4);
            for i in 0..n {
                for ch in chs {
                    data.extend_from_slice(&(ch[i] as f32).to_le_bytes());
                }
            }
            let ac = chs.len().to_string();
            ff(
                &[
                    OsStr::new("-y"),
                    OsStr::new("-f"),
                    OsStr::new("f32le"),
                    OsStr::new("-ar"),
                    OsStr::new("44100"),
                    OsStr::new("-ac"),
                    OsStr::new(&ac),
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
            let bytes = match chs {
                [mono] => dsp::wav_bytes(mono),
                [l, r] => dsp::wav_bytes_stereo(l, r),
                _ => return Err("Неподдерживаемое число каналов".into()),
            };
            std::fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
        }
        std::fs::rename(&tmp, path).map_err(|e| e.to_string())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res
}

struct MixSource {
    dry: Vec<f32>,
    wet: Vec<f32>,
    pos: usize,
    channels: u16,
    rate: u32,
    target: Arc<AtomicU32>,
    current: f32,
    alpha: f32,
}

impl Iterator for MixSource {
    type Item = f32;

    fn next(&mut self) -> Option<f32> {
        if self.pos >= self.dry.len().min(self.wet.len()) {
            return None;
        }
        if self.pos % self.channels as usize == 0 {
            let target = f32::from_bits(self.target.load(Ordering::Relaxed));
            self.current += (target - self.current) * self.alpha;
        }
        let d = self.dry[self.pos];
        let w = self.wet[self.pos];
        self.pos += 1;
        Some(d * (1.0 - self.current) + w * self.current)
    }
}

impl rodio::Source for MixSource {
    fn current_frame_len(&self) -> Option<usize> {
        None
    }

    fn channels(&self) -> u16 {
        self.channels
    }

    fn sample_rate(&self) -> u32 {
        self.rate
    }

    fn total_duration(&self) -> Option<std::time::Duration> {
        let frames = self.dry.len() / self.channels as usize;
        Some(std::time::Duration::from_secs_f64(frames as f64 / self.rate as f64))
    }
}

struct Player {
    _stream: rodio::OutputStream,
    _sink: rodio::Sink,
    target: Option<Arc<AtomicU32>>,
}

impl Player {
    fn set_intensity_pct(&self, pct: f32) {
        if let Some(target) = &self.target {
            let v = (pct / 100.0).clamp(0.0, 1.0);
            target.store(v.to_bits(), Ordering::Relaxed);
        }
    }
}

fn play(y: Vec<f64>) -> Result<Player, String> {
    let (stream, handle) = rodio::OutputStream::try_default().map_err(|e| e.to_string())?;
    let sink = rodio::Sink::try_new(&handle).map_err(|e| e.to_string())?;
    let samples: Vec<f32> = y.into_iter().map(|v| v as f32).collect();
    sink.append(rodio::buffer::SamplesBuffer::new(1, SR as u32, samples));
    sink.play();
    Ok(Player {
        _stream: stream,
        _sink: sink,
        target: None,
    })
}

fn play_spatial(dry: Vec<f32>, wet: Vec<f32>, intensity_pct: f32) -> Result<Player, String> {
    let (stream, handle) = rodio::OutputStream::try_default().map_err(|e| e.to_string())?;
    let sink = rodio::Sink::try_new(&handle).map_err(|e| e.to_string())?;
    let target = Arc::new(AtomicU32::new(
        ((intensity_pct / 100.0).clamp(0.0, 1.0)).to_bits(),
    ));
    let rate = SR as u32;
    let alpha = 1.0 - (-1.0 / (0.012 * rate as f32)).exp();
    let source = MixSource {
        dry,
        wet,
        pos: 0,
        channels: 2,
        rate,
        target: target.clone(),
        current: intensity_pct / 100.0,
        alpha,
    };
    sink.append(source);
    sink.play();
    Ok(Player {
        _stream: stream,
        _sink: sink,
        target: Some(target),
    })
}

struct Playback {
    msg: String,
    dry: Vec<f32>,
    wet: Option<Vec<f32>>,
    intensity: f32,
}

enum Event {
    Msg(String),
    Play(Playback),
    Err(String),
}

#[derive(Clone, Debug, PartialEq)]
struct UserPreset {
    name: String,
    room_base: bool,
    distance: f32,
    stereo_width: f32,
    early_reflections: f32,
    reverb: f32,
    room_decay: f32,
    mic_color: f32,
}

impl UserPreset {
    fn from_settings(name: String, s: &VrSettings) -> Self {
        Self {
            name,
            room_base: s.room_base,
            distance: s.distance,
            stereo_width: s.stereo_width,
            early_reflections: s.early_reflections,
            reverb: s.reverb,
            room_decay: s.room_decay,
            mic_color: s.mic_color,
        }
    }

    fn apply(&self, s: &mut VrSettings) {
        s.preset = Preset::Custom;
        s.room_base = self.room_base;
        s.distance = self.distance;
        s.stereo_width = self.stereo_width;
        s.early_reflections = self.early_reflections;
        s.reverb = self.reverb;
        s.room_decay = self.room_decay;
        s.mic_color = self.mic_color;
    }
}

fn config_path() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from))
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from("."));
    base.join("background-mixer-voiceroom.txt")
}

fn encode_config(s: &VrSettings, presets: &[UserPreset]) -> String {
    let preset = match s.preset {
        Preset::Selfie => 0,
        Preset::Room => 1,
        Preset::Custom => 2,
    };
    let mut out = String::new();
    out.push_str(&format!("enabled={}\n", s.enabled as u8));
    out.push_str(&format!("preset={}\n", preset));
    out.push_str(&format!("room_base={}\n", s.room_base as u8));
    out.push_str(&format!("intensity={}\n", s.intensity));
    out.push_str(&format!("distance={}\n", s.distance));
    out.push_str(&format!("stereo_width={}\n", s.stereo_width));
    out.push_str(&format!("early={}\n", s.early_reflections));
    out.push_str(&format!("reverb={}\n", s.reverb));
    out.push_str(&format!("room_decay={}\n", s.room_decay));
    out.push_str(&format!("mic_color={}\n", s.mic_color));
    out.push_str(&format!("saved={}\n", presets.len()));
    for (i, p) in presets.iter().enumerate() {
        let name = p.name.replace('\n', " ").replace('\r', " ");
        out.push_str(&format!("saved{i}_name={name}\n"));
        out.push_str(&format!("saved{i}_room={}\n", p.room_base as u8));
        out.push_str(&format!("saved{i}_distance={}\n", p.distance));
        out.push_str(&format!("saved{i}_width={}\n", p.stereo_width));
        out.push_str(&format!("saved{i}_early={}\n", p.early_reflections));
        out.push_str(&format!("saved{i}_reverb={}\n", p.reverb));
        out.push_str(&format!("saved{i}_decay={}\n", p.room_decay));
        out.push_str(&format!("saved{i}_color={}\n", p.mic_color));
    }
    out
}

fn decode_config(text: &str) -> Option<(VrSettings, Vec<UserPreset>)> {
    let mut map = std::collections::HashMap::new();
    for line in text.lines() {
        if let Some((k, v)) = line.split_once('=') {
            map.insert(k.trim().to_string(), v.trim().to_string());
        }
    }
    if map.is_empty() {
        return None;
    }
    let get = |k: &str| map.get(k).map(String::as_str);
    let num = |k: &str, def: f32| -> f32 {
        get(k)
            .and_then(|v| v.parse::<f32>().ok())
            .filter(|v| v.is_finite())
            .unwrap_or(def)
    };
    let flag = |k: &str| matches!(get(k), Some("1") | Some("true"));
    let mut s = VrSettings::default();
    s.enabled = flag("enabled");
    s.preset = match get("preset") {
        Some("1") => Preset::Room,
        Some("2") => Preset::Custom,
        _ => Preset::Selfie,
    };
    s.room_base = flag("room_base");
    s.intensity = num("intensity", s.intensity).clamp(0.0, 100.0);
    s.distance = num("distance", s.distance).clamp(0.1, 5.0);
    s.stereo_width = num("stereo_width", s.stereo_width).clamp(0.0, 150.0);
    s.early_reflections = num("early", s.early_reflections).clamp(0.0, 200.0);
    s.reverb = num("reverb", s.reverb).clamp(0.0, 200.0);
    s.room_decay = num("room_decay", s.room_decay).clamp(0.1, 1.2);
    s.mic_color = num("mic_color", s.mic_color).clamp(0.0, 100.0);

    let mut presets = Vec::new();
    let count = get("saved").and_then(|v| v.parse::<usize>().ok()).unwrap_or(0);
    for i in 0..count.min(64) {
        let Some(name) = get(&format!("saved{i}_name")) else {
            continue;
        };
        if name.is_empty() {
            continue;
        }
        let p = UserPreset {
            name: name.to_string(),
            room_base: flag(&format!("saved{i}_room")),
            distance: num(&format!("saved{i}_distance"), 0.6).clamp(0.1, 5.0),
            stereo_width: num(&format!("saved{i}_width"), 100.0).clamp(0.0, 150.0),
            early_reflections: num(&format!("saved{i}_early"), 100.0).clamp(0.0, 200.0),
            reverb: num(&format!("saved{i}_reverb"), 100.0).clamp(0.0, 200.0),
            room_decay: num(&format!("saved{i}_decay"), 0.24).clamp(0.1, 1.2),
            mic_color: num(&format!("saved{i}_color"), 100.0).clamp(0.0, 100.0),
        };
        presets.push(p);
    }
    Some((s, presets))
}

fn save_config(s: &VrSettings, presets: &[UserPreset]) {
    let path = config_path();
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(path, encode_config(s, presets));
}

fn load_config() -> Option<(VrSettings, Vec<UserPreset>)> {
    let text = std::fs::read_to_string(config_path()).ok()?;
    decode_config(&text)
}

fn place_copy(dst: &mut [f64], src: &[f64], pos: usize) {
    if pos >= dst.len() {
        return;
    }
    let end = (pos + src.len()).min(dst.len());
    dst[pos..end].copy_from_slice(&src[..end - pos]);
}

fn build_spatial(
    vl: &[f64],
    vr: &[f64],
    mono: &[f64],
    bg: &[f64],
    pos: usize,
    len: usize,
    db: f64,
    rev: bool,
    s: &VrSettings,
) -> (Stereo, Stereo) {
    let n = vl.len().min(vr.len()).min(mono.len());
    let room = if rev { dsp::room(mono) } else { Vec::new() };
    let mut in_l = Vec::with_capacity(n);
    let mut in_r = Vec::with_capacity(n);
    for i in 0..n {
        let rv = room.get(i).copied().unwrap_or(0.0);
        in_l.push(vl[i] + rv);
        in_r.push(vr[i] + rv);
    }
    let (dry_v, wet_v) = voiceroom::render_stereo(&in_l, &in_r, SR, s);
    let mut dry = Stereo {
        l: vec![0.0; len],
        r: vec![0.0; len],
    };
    let mut wet = Stereo {
        l: vec![0.0; len],
        r: vec![0.0; len],
    };
    place_copy(&mut dry.l, &dry_v.l, pos);
    place_copy(&mut dry.r, &dry_v.r, pos);
    place_copy(&mut wet.l, &wet_v.l, pos);
    place_copy(&mut wet.r, &wet_v.r, pos);
    let gain = 10f64.powf(-db / 20.0);
    for i in 0..len {
        let b = bg[i] * gain;
        dry.l[i] += b;
        dry.r[i] += b;
        wet.l[i] += b;
        wet.r[i] += b;
    }
    let dry_peak = dry
        .l
        .iter()
        .chain(&dry.r)
        .fold(0.0f64, |m, v| m.max(v.abs()));
    if dry_peak > 0.97 {
        let k = 0.97 / dry_peak;
        for v in dry.l.iter_mut().chain(dry.r.iter_mut()) {
            *v *= k;
        }
    }
    let wet_peak = wet
        .l
        .iter()
        .chain(&wet.r)
        .fold(0.0f64, |m, v| m.max(v.abs()));
    if wet_peak > 0.98 {
        let k = 0.98 / wet_peak;
        for v in wet.l.iter_mut().chain(wet.r.iter_mut()) {
            *v *= k;
        }
    }
    (dry, wet)
}

fn interleave(dry: &Stereo, wet: &Stereo) -> (Vec<f32>, Vec<f32>) {
    let n = dry.l.len().min(dry.r.len());
    let mut d = Vec::with_capacity(n * 2);
    let mut w = Vec::with_capacity(n * 2);
    for i in 0..n {
        d.push(dry.l[i] as f32);
        d.push(dry.r[i] as f32);
        w.push(wet.l[i] as f32);
        w.push(wet.r[i] as f32);
    }
    (d, w)
}

struct MixerApp {
    paths: [Option<PathBuf>; 2],
    labels: [String; 2],
    level: f32,
    rev: bool,
    clean: bool,
    offset_input: Entity<InputState>,
    status: String,
    status_err: bool,
    busy: bool,
    player: Option<Player>,
    vr: VrSettings,
    vr_dirty: bool,
    presets: Vec<UserPreset>,
    preset_name_input: Entity<InputState>,
    compare_dry: bool,
    level_slider: Entity<SliderState>,
    intensity_slider: Entity<SliderState>,
    distance_slider: Entity<SliderState>,
    stereo_width_slider: Entity<SliderState>,
    early_slider: Entity<SliderState>,
    reverb_slider: Entity<SliderState>,
    room_decay_slider: Entity<SliderState>,
    mic_color_slider: Entity<SliderState>,
    advanced_open: bool,
    _subscriptions: Vec<Subscription>,
}

impl MixerApp {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        window.set_window_title("Background Mixer");
        let (vr, presets) = load_config().unwrap_or_else(|| (VrSettings::default(), Vec::new()));
        let offset_input = cx.new(|cx| InputState::new(window, cx).default_value("0"));
        let preset_name_input = cx.new(|cx| {
            InputState::new(window, cx).default_value("Мой пресет")
        });
        let level_slider = cx.new(|_| {
            SliderState::new()
                .min(-55.0)
                .max(-5.0)
                .step(1.0)
                .default_value(-30.0)
        });
        let intensity_slider = cx.new(|_| {
            SliderState::new()
                .min(0.0)
                .max(100.0)
                .step(1.0)
                .default_value(vr.intensity)
        });
        let distance_slider = cx.new(|_| {
            SliderState::new()
                .min(0.1)
                .max(5.0)
                .step(0.05)
                .default_value(vr.distance)
                .mapping(ValueMapping::Logarithmic)
        });
        let stereo_width_slider = cx.new(|_| {
            SliderState::new()
                .min(0.0)
                .max(150.0)
                .step(1.0)
                .default_value(vr.stereo_width)
        });
        let early_slider = cx.new(|_| {
            SliderState::new()
                .min(0.0)
                .max(200.0)
                .step(1.0)
                .default_value(vr.early_reflections)
        });
        let reverb_slider = cx.new(|_| {
            SliderState::new()
                .min(0.0)
                .max(200.0)
                .step(1.0)
                .default_value(vr.reverb)
        });
        let room_decay_slider = cx.new(|_| {
            SliderState::new()
                .min(0.1)
                .max(1.2)
                .step(0.01)
                .default_value(vr.room_decay)
        });
        let mic_color_slider = cx.new(|_| {
            SliderState::new()
                .min(0.0)
                .max(100.0)
                .step(1.0)
                .default_value(vr.mic_color)
        });

        let mut subscriptions = Vec::new();
        subscriptions.push(cx.subscribe(
            &level_slider,
            |this: &mut Self, _, event: &SliderEvent, cx| {
                if let SliderEvent::Change(value) = event {
                    this.level = value.start().clamp(-55.0, -5.0);
                    cx.notify();
                }
            },
        ));
        subscriptions.push(cx.subscribe(
            &intensity_slider,
            |this: &mut Self, _, event: &SliderEvent, cx| match event {
                SliderEvent::Change(value) => {
                    this.vr.intensity = value.start().clamp(0.0, 100.0);
                    this.apply_player_intensity();
                    this.vr_dirty = true;
                    cx.notify();
                }
                SliderEvent::Release(_) => this.persist(),
            },
        ));
        subscriptions.push(cx.subscribe(
            &distance_slider,
            |this: &mut Self, _, event: &SliderEvent, cx| {
                this.on_advanced_slider(event, cx, |vr, value| vr.distance = value.clamp(0.1, 5.0));
            },
        ));
        subscriptions.push(cx.subscribe(
            &stereo_width_slider,
            |this: &mut Self, _, event: &SliderEvent, cx| {
                this.on_advanced_slider(event, cx, |vr, value| {
                    vr.stereo_width = value.clamp(0.0, 150.0)
                });
            },
        ));
        subscriptions.push(cx.subscribe(
            &early_slider,
            |this: &mut Self, _, event: &SliderEvent, cx| {
                this.on_advanced_slider(event, cx, |vr, value| {
                    vr.early_reflections = value.clamp(0.0, 200.0)
                });
            },
        ));
        subscriptions.push(cx.subscribe(
            &reverb_slider,
            |this: &mut Self, _, event: &SliderEvent, cx| {
                this.on_advanced_slider(event, cx, |vr, value| {
                    vr.reverb = value.clamp(0.0, 200.0)
                });
            },
        ));
        subscriptions.push(cx.subscribe(
            &room_decay_slider,
            |this: &mut Self, _, event: &SliderEvent, cx| {
                this.on_advanced_slider(event, cx, |vr, value| {
                    vr.room_decay = value.clamp(0.1, 1.2)
                });
            },
        ));
        subscriptions.push(cx.subscribe(
            &mic_color_slider,
            |this: &mut Self, _, event: &SliderEvent, cx| {
                this.on_advanced_slider(event, cx, |vr, value| {
                    vr.mic_color = value.clamp(0.0, 100.0)
                });
            },
        ));

        Self {
            paths: [None, None],
            labels: ["Файл не выбран".into(), "Файл не выбран".into()],
            level: -30.0,
            rev: false,
            clean: true,
            offset_input,
            status: "Выбери две записи. Обработка идёт локально.".into(),
            status_err: false,
            busy: false,
            player: None,
            vr,
            vr_dirty: false,
            presets,
            preset_name_input,
            compare_dry: false,
            level_slider,
            intensity_slider,
            distance_slider,
            stereo_width_slider,
            early_slider,
            reverb_slider,
            room_decay_slider,
            mic_color_slider,
            advanced_open: false,
            _subscriptions: subscriptions,
        }
    }

    fn stop(&mut self) {
        self.player = None;
    }

    fn choose(&mut self, i: usize, cx: &mut Context<Self>) {
        let title = ["Выбери голос", "Выбери фон"][i];
        if let Some(p) = rfd::FileDialog::new().set_title(title).pick_file() {
            self.stop();
            let name = p
                .file_name()
                .map(|n| {
                    let truncated: String = n.to_string_lossy().chars().rev().take(44).collect();
                    truncated.chars().rev().collect()
                })
                .unwrap_or_default();
            self.labels[i] = name;
            self.paths[i] = Some(p);
            cx.notify();
        }
    }

    fn set_status(&mut self, text: impl Into<String>, error: bool) {
        self.status = text.into();
        self.status_err = error;
    }

    fn apply_player_intensity(&self) {
        if let Some(player) = &self.player {
            player.set_intensity_pct(if self.compare_dry { 0.0 } else { self.vr.intensity });
        }
    }

    fn persist(&mut self) {
        save_config(&self.vr, &self.presets);
        self.vr_dirty = false;
    }

    fn apply_mode(&mut self, level: f32, rev: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.level = level;
        self.rev = rev;
        self.level_slider
            .update(cx, |state, cx| state.set_value(level, window, cx));
        cx.notify();
    }

    fn on_advanced_slider(
        &mut self,
        event: &SliderEvent,
        cx: &mut Context<Self>,
        apply: impl FnOnce(&mut VrSettings, f32),
    ) {
        match event {
            SliderEvent::Change(value) => {
                apply(&mut self.vr, value.start());
                self.vr.touch_custom();
                self.vr_dirty = true;
                cx.notify();
            }
            SliderEvent::Release(_) => self.persist(),
        }
    }

    fn sync_vr_sliders(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let vr = self.vr.clone();
        self.intensity_slider
            .update(cx, |state, cx| state.set_value(vr.intensity, window, cx));
        self.distance_slider
            .update(cx, |state, cx| state.set_value(vr.distance, window, cx));
        self.stereo_width_slider
            .update(cx, |state, cx| state.set_value(vr.stereo_width, window, cx));
        self.early_slider
            .update(cx, |state, cx| state.set_value(vr.early_reflections, window, cx));
        self.reverb_slider
            .update(cx, |state, cx| state.set_value(vr.reverb, window, cx));
        self.room_decay_slider
            .update(cx, |state, cx| state.set_value(vr.room_decay, window, cx));
        self.mic_color_slider
            .update(cx, |state, cx| state.set_value(vr.mic_color, window, cx));
    }

    fn select_preset(&mut self, preset: Preset, window: &mut Window, cx: &mut Context<Self>) {
        if self.vr.preset == preset {
            return;
        }
        self.vr.select_preset(preset);
        self.sync_vr_sliders(window, cx);
        self.apply_player_intensity();
        self.persist();
        cx.notify();
    }

    fn reset_vr(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let enabled = self.vr.enabled;
        self.vr = VrSettings::default();
        self.vr.enabled = enabled;
        self.compare_dry = false;
        self.sync_vr_sliders(window, cx);
        self.apply_player_intensity();
        self.persist();
        cx.notify();
    }

    fn load_preset(&mut self, i: usize, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(preset) = self.presets.get(i).cloned() {
            preset.apply(&mut self.vr);
            self.sync_vr_sliders(window, cx);
            self.apply_player_intensity();
            self.persist();
            cx.notify();
        }
    }

    fn save_preset(&mut self, cx: &mut Context<Self>) {
        let name = self
            .preset_name_input
            .read(cx)
            .value()
            .trim()
            .to_string();
        if name.is_empty() {
            return;
        }
        let preset = UserPreset::from_settings(name.clone(), &self.vr);
        if let Some(i) = self.presets.iter().position(|p| p.name == name) {
            self.presets[i] = preset;
        } else {
            self.presets.push(preset);
        }
        self.persist();
        cx.notify();
    }

    fn action(&mut self, mode: &'static str, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let (Some(voice_path), Some(bg_path)) = (self.paths[0].clone(), self.paths[1].clone())
        else {
            self.set_status("Сначала выбери оба файла.", false);
            cx.notify();
            return;
        };
        let offset_text = self.offset_input.read(cx).value().to_string();
        let off = match offset_text.replace(',', ".").parse::<f64>() {
            Ok(offset) => offset,
            Err(_) => {
                self.set_status("Отступ задаётся в секундах.", true);
                cx.notify();
                return;
            }
        };
        let mut dest: Option<PathBuf> = None;
        if mode == "save" {
            let Some(mut path) = rfd::FileDialog::new()
                .set_file_name("Mix.wav")
                .add_filter("WAV", &["wav"])
                .add_filter("MP3", &["mp3"])
                .save_file()
            else {
                return;
            };
            if path.extension().is_none() {
                path.set_extension("wav");
            }
            if [&voice_path, &bg_path].iter().any(|src| {
                src.canonicalize().ok() == path.canonicalize().ok() && path.canonicalize().is_ok()
            }) {
                self.set_status("Дай результату новое имя.", true);
                cx.notify();
                return;
            }
            dest = Some(path);
        } else if mode == "all" {
            let Some(dir) = rfd::FileDialog::new().pick_folder() else {
                return;
            };
            dest = Some(dir);
        }
        self.stop();
        self.busy = true;
        self.set_status("Обработка…", false);
        cx.notify();
        let db = -self.level as f64;
        let rev = self.rev;
        let clean = self.clean;
        let settings = self.vr.clone();
        cx.spawn(async move |this, cx| {
            let event = cx
                .background_spawn(async move {
                    (|| -> Result<Event, String> {
                        let background = read(&bg_path)?;
                        if settings.enabled {
                            let (left, right) = read_stereo(&voice_path)?;
                            let n_frames = left.len().min(right.len());
                            let voice: Vec<f64> = left[..n_frames]
                                .iter()
                                .zip(&right[..n_frames])
                                .map(|(a, b)| 0.5 * (a + b))
                                .collect();
                            let (b, pos) = dsp::prepare(&voice, &background, off, clean)?;
                            let len = b.len();
                            match mode {
                                "all" => {
                                    let folder = unique_folder(dest.unwrap());
                                    std::fs::create_dir_all(&folder)
                                        .map_err(|e| e.to_string())?;
                                    for (name, d, r) in MODES {
                                        let (dry, wet) = build_spatial(
                                            &left,
                                            &right,
                                            &voice,
                                            &b,
                                            pos,
                                            len,
                                            d as f64,
                                            r,
                                            &settings,
                                        );
                                        let out =
                                            voiceroom::blend(&dry, &wet, settings.intensity);
                                        save_stereo(
                                            &folder.join(format!("{name}.wav")),
                                            &out.l,
                                            &out.r,
                                        )?;
                                    }
                                    Ok(Event::Msg(format!("Готово • {}", folder.display())))
                                }
                                "save" => {
                                    let dest = dest.unwrap();
                                    let (dry, wet) = build_spatial(
                                        &left,
                                        &right,
                                        &voice,
                                        &b,
                                        pos,
                                        len,
                                        db,
                                        rev,
                                        &settings,
                                    );
                                    let out = voiceroom::blend(&dry, &wet, settings.intensity);
                                    save_stereo(&dest, &out.l, &out.r)?;
                                    Ok(Event::Msg(format!("Сохранено • {}", dest.display())))
                                }
                                _ => {
                                    let (dry, wet) = build_spatial(
                                        &left,
                                        &right,
                                        &voice,
                                        &b,
                                        pos,
                                        len,
                                        db,
                                        rev,
                                        &settings,
                                    );
                                    let msg = format!(
                                        "Прослушивание • {:.2} с",
                                        len as f64 / SR as f64
                                    );
                                    let (dry, wet) = interleave(&dry, &wet);
                                    Ok(Event::Play(Playback {
                                        msg,
                                        dry,
                                        wet: Some(wet),
                                        intensity: settings.intensity,
                                    }))
                                }
                            }
                        } else {
                            let voice = read(&voice_path)?;
                            let (b, pos) = dsp::prepare(&voice, &background, off, clean)?;
                            let len = b.len();
                            let wet = dsp::place(&dsp::room(&voice), len, pos);
                            let voice = dsp::place(&voice, len, pos);
                            let wet = |r: bool| if r { wet.as_slice() } else { &[][..] };
                            match mode {
                                "all" => {
                                    let folder = unique_folder(dest.unwrap());
                                    std::fs::create_dir_all(&folder)
                                        .map_err(|e| e.to_string())?;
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
                                    let msg = format!(
                                        "Прослушивание • {:.2} с",
                                        y.len() as f64 / SR as f64
                                    );
                                    let dry: Vec<f32> =
                                        y.into_iter().map(|v| v as f32).collect();
                                    Ok(Event::Play(Playback {
                                        msg,
                                        dry,
                                        wet: None,
                                        intensity: 100.0,
                                    }))
                                }
                            }
                        }
                    })()
                    .unwrap_or_else(Event::Err)
                })
                .await;
            this.update(cx, |this, cx| {
                this.busy = false;
                match event {
                    Event::Msg(message) => this.set_status(message, false),
                    Event::Err(message) => this.set_status(message, true),
                    Event::Play(playback) => {
                        let result = match playback.wet {
                            Some(wet) => {
                                play_spatial(playback.dry, wet, playback.intensity)
                            }
                            None => {
                                let y: Vec<f64> =
                                    playback.dry.into_iter().map(|v| v as f64).collect();
                                play(y)
                            }
                        };
                        match result {
                            Ok(player) => {
                                this.player = Some(player);
                                this.apply_player_intensity();
                                this.set_status(playback.msg, false);
                            }
                            Err(error) => this.set_status(error, true),
                        }
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn render_file_row(
        &self,
        index: usize,
        title: &'static str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        h_flex()
            .gap_3()
            .items_center()
            .child(div().w_16().child(Label::new(title)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child(self.labels[index].clone()),
            )
            .child(
                Button::new(("choose", index))
                    .outline()
                    .label("Выбрать…")
                    .on_click(cx.listener(move |this, _, _, cx| this.choose(index, cx))),
            )
    }

    fn render_header(&self, cx: &Context<Self>) -> impl IntoElement {
        v_flex()
            .gap_1()
            .child(
                Label::new("Background Mixer")
                    .text_2xl()
                    .font_weight(FontWeight::SEMIBOLD),
            )
            .child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("Микс голоса и фона. Файлы обрабатываются локально."),
            )
    }

    fn render_sources(&self, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .gap_3()
            .child(
                Label::new("Записи")
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD),
            )
            .child(self.render_file_row(0, "Голос", cx))
            .child(self.render_file_row(1, "Фон", cx))
    }

    fn render_level(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let mut mode_buttons = Vec::new();
        for (ix, (name, distance, room)) in MODES.into_iter().enumerate() {
            let level = -(distance as f32);
            let active = (self.level - level).abs() < 0.5 && self.rev == room;
            mode_buttons.push(
                Button::new(("mode", ix))
                    .label(format!("{name} −{distance}"))
                    .outline()
                    .selected(active)
                    .flex_1()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.apply_mode(-(distance as f32), room, window, cx)
                    })),
            );
        }
        v_flex()
            .gap_3()
            .child(
                Label::new("Уровень фона")
                    .text_sm()
                    .font_weight(FontWeight::SEMIBOLD),
            )
            .child(h_flex().gap_2().children(mode_buttons))
            .child(
                Label::new("Фон относительно активной речи, дБ")
                    .text_xs()
                    .text_color(cx.theme().muted_foreground),
            )
            .child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .child(
                        Slider::new(&self.level_slider)
                            .flex_1()
                            .min_w_0()
                            .accessibility_label("Фон относительно активной речи, дБ"),
                    )
                    .child(
                        div()
                            .w_16()
                            .text_right()
                            .text_sm()
                            .child(format!("{:.0} дБ", self.level)),
                    ),
            )
            .child(
                h_flex()
                    .gap_4()
                    .items_center()
                    .child(
                        Checkbox::new("room-acoustics")
                            .label("Акустика комнаты")
                            .checked(self.rev)
                            .on_change(cx.listener(|this, checked, _, cx| {
                                this.rev = *checked;
                                cx.notify();
                            })),
                    )
                    .child(
                        Checkbox::new("clean-spikes")
                            .label("Приглушить всплески фона")
                            .checked(self.clean)
                            .on_change(cx.listener(|this, checked, _, cx| {
                                this.clean = *checked;
                                cx.notify();
                            })),
                    ),
            )
            .child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .child(div().w_64().child(Label::new("Пропустить в начале фона, с")))
                    .child(Input::new(&self.offset_input).w_24()),
            )
    }

    fn render_voiceroom(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let vr_on = self.vr.enabled;
        let mut preset_buttons = Vec::new();
        for (ix, (label, preset)) in [
            ("Selfie", Preset::Selfie),
            ("Room", Preset::Room),
            ("Custom", Preset::Custom),
        ]
        .into_iter()
        .enumerate()
        {
            let active = self.vr.preset == preset;
            preset_buttons.push(
                Button::new(("vr-preset", ix))
                    .label(label)
                    .outline()
                    .selected(active)
                    .disabled(!vr_on)
                    .flex_1()
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.select_preset(preset, window, cx)
                    })),
            );
        }

        let mut advanced = v_flex()
            .w_full()
            .gap_3()
            .pt_3()
            .child(slider_row(
                "Distance",
                self.distance_slider.clone(),
                format!("{:.2} м", self.vr.distance),
                !vr_on,
            ))
            .child(slider_row(
                "Stereo Width",
                self.stereo_width_slider.clone(),
                format!("{:.0} %", self.vr.stereo_width),
                !vr_on,
            ))
            .child(slider_row(
                "Early Reflections",
                self.early_slider.clone(),
                format!("{:.0} %", self.vr.early_reflections),
                !vr_on,
            ))
            .child(slider_row(
                "Reverb",
                self.reverb_slider.clone(),
                format!("{:.0} %", self.vr.reverb),
                !vr_on,
            ))
            .child(slider_row(
                "Room Decay",
                self.room_decay_slider.clone(),
                format!("{:.2} с", self.vr.room_decay),
                !vr_on,
            ))
            .child(slider_row(
                "Microphone Color",
                self.mic_color_slider.clone(),
                format!("{:.0} %", self.vr.mic_color),
                !vr_on,
            ))
            .child(
                h_flex()
                    .gap_3()
                    .items_center()
                    .child(div().w_48().child(Label::new("Свой пресет")))
                    .child(
                        Input::new(&self.preset_name_input)
                            .flex_1()
                            .min_w_0()
                            .disabled(!vr_on),
                    )
                    .child(
                        Button::new("save-preset")
                            .outline()
                            .label("Сохранить")
                            .disabled(!vr_on)
                            .on_click(
                                cx.listener(|this, _, _, cx| this.save_preset(cx)),
                            ),
                    ),
            );

        if !self.presets.is_empty() {
            let entries: Vec<(usize, String)> = self
                .presets
                .iter()
                .enumerate()
                .map(|(i, preset)| (i, preset.name.clone()))
                .collect();
            let mut saved = Vec::new();
            for (i, name) in entries {
                saved.push(
                    Button::new(("saved-preset", i))
                        .label(name)
                        .small()
                        .outline()
                        .disabled(!vr_on)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.load_preset(i, window, cx)
                        })),
                );
            }
            advanced = advanced.child(
                h_flex()
                    .gap_2()
                    .items_center()
                    .flex_wrap()
                    .child(
                        Label::new("Мои пресеты")
                            .text_sm()
                            .text_color(cx.theme().muted_foreground),
                    )
                    .children(saved),
            );
        }

        let advanced_open = self.advanced_open;
        v_flex()
            .gap_3()
            .child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .child(
                        Label::new("VoiceRoom / Пространственное звучание")
                            .text_base()
                            .font_weight(FontWeight::SEMIBOLD),
                    )
                    .child(
                        Switch::new("vr-enabled")
                            .label("Включить")
                            .checked(vr_on)
                            .on_change(cx.listener(|this, enabled, _, cx| {
                                this.vr.enabled = *enabled;
                                this.persist();
                                cx.notify();
                            })),
                    ),
            )
            .child(h_flex().gap_2().children(preset_buttons))
            .child(slider_row(
                "Intensity",
                self.intensity_slider.clone(),
                format!("{:.0} %", self.vr.intensity),
                !vr_on,
            ))
            .child(
                h_flex()
                    .gap_4()
                    .items_center()
                    .child(
                        Checkbox::new("compare-dry")
                            .label("Сравнить с оригиналом (A/B)")
                            .checked(self.compare_dry)
                            .disabled(!vr_on)
                            .on_change(cx.listener(|this, checked, _, cx| {
                                this.compare_dry = *checked;
                                this.apply_player_intensity();
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("reset-vr")
                            .outline()
                            .small()
                            .label("Сбросить")
                            .disabled(!vr_on)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.reset_vr(window, cx)
                            })),
                    ),
            )
            .child(
                Collapsible::new()
                    .motion_id("advanced-settings")
                    .items_start()
                    .open(advanced_open)
                    .child(
                        Button::new("toggle-advanced")
                            .ghost()
                            .small()
                            .label(if advanced_open {
                                "Скрыть дополнительные настройки"
                            } else {
                                "Дополнительные настройки"
                            })
                            .icon(if advanced_open {
                                IconName::ChevronUp
                            } else {
                                IconName::ChevronDown
                            })
                            .disabled(!vr_on)
                            .on_click(cx.listener(|this, _, _window, cx| {
                                this.advanced_open = !this.advanced_open;
                                cx.notify();
                            })),
                    )
                    .content(advanced),
            )
    }

    fn render_actions(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        v_flex()
            .gap_3()
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("play")
                            .primary()
                            .label("▶  Слушать")
                            .flex_1()
                            .disabled(self.busy)
                            .on_click(cx.listener(|this, _, _, cx| this.action("play", cx))),
                    )
                    .child(
                        Button::new("stop")
                            .outline()
                            .label("Стоп")
                            .flex_1()
                            .disabled(self.busy || self.player.is_none())
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.stop();
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("save")
                            .outline()
                            .label("Сохранить…")
                            .flex_1()
                            .disabled(self.busy)
                            .on_click(cx.listener(|this, _, _, cx| this.action("save", cx))),
                    ),
            )
            .child(
                Button::new("export-all")
                    .outline()
                    .label("Экспорт всех четырёх вариантов в WAV…")
                    .w_full()
                    .disabled(self.busy)
                    .on_click(cx.listener(|this, _, _, cx| this.action("all", cx))),
            )
    }

    fn render_status(&self, cx: &Context<Self>) -> impl IntoElement {
        div()
            .p_3()
            .rounded(cx.theme().radius)
            .border_1()
            .border_color(if self.status_err {
                cx.theme().danger.opacity(0.4)
            } else {
                cx.theme().border
            })
            .bg(if self.status_err {
                cx.theme().danger.opacity(0.08)
            } else {
                cx.theme().muted.opacity(0.5)
            })
            .text_sm()
            .text_color(if self.status_err {
                cx.theme().danger
            } else {
                cx.theme().muted_foreground
            })
            .child(self.status.clone())
    }
}

impl Render for MixerApp {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let mut content = v_flex()
            .p_4()
            .gap_4()
            .child(self.render_header(cx))
            .child(self.render_sources(cx))
            .child(self.render_level(cx))
            .child(div().h(px(1.)).bg(cx.theme().border))
            .child(self.render_voiceroom(cx))
            .child(div().h(px(1.)).bg(cx.theme().border))
            .child(self.render_actions(cx))
            .child(self.render_status(cx));
        if self.busy {
            content = content.child(
                div()
                    .text_sm()
                    .text_color(cx.theme().muted_foreground)
                    .child("Идёт обработка…"),
            );
        }
        v_flex()
            .size_full()
            .bg(cx.theme().background)
            .text_color(cx.theme().foreground)
            .overflow_y_scrollbar()
            .child(content)
    }
}

impl Drop for MixerApp {
    fn drop(&mut self) {
        if self.vr_dirty {
            self.persist();
        }
    }
}

fn slider_row(
    label: &'static str,
    state: Entity<SliderState>,
    value: String,
    disabled: bool,
) -> impl IntoElement {
    h_flex()
        .gap_3()
        .items_center()
        .child(div().w_48().child(Label::new(label)))
        .child(
            Slider::new(&state)
                .flex_1()
                .min_w_0()
                .disabled(disabled)
                .accessibility_label(label),
        )
        .child(
            div()
                .w_16()
                .text_right()
                .text_sm()
                .child(value),
        )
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

fn window_options(cx: &mut App) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
            None,
            size(px(720.), px(820.)),
            cx,
        ))),
        titlebar: Some(TitlebarOptions {
            title: Some("Background Mixer".into()),
            ..Default::default()
        }),
        window_min_size: Some(size(px(620.), px(680.))),
        ..Default::default()
    }
}

fn main() {
    application()
        .with_assets(assets::Assets)
        .run(|cx| {
            init(cx);
            open_window(window_options(cx), cx, |window, cx| {
                cx.new(|cx| MixerApp::new(window, cx))
            })
            .detach_and_log_err(cx);
        });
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

    #[test]
    fn config_roundtrip_preserves_voiceroom_settings_and_presets() {
        let mut s = VrSettings::default();
        s.enabled = true;
        s.select_preset(Preset::Room);
        s.touch_custom();
        s.intensity = 42.0;
        s.distance = 2.5;
        s.stereo_width = 80.0;
        s.early_reflections = 120.0;
        s.reverb = 70.0;
        s.room_decay = 0.55;
        s.mic_color = 60.0;
        let p = UserPreset {
            name: "Мой голос".into(),
            room_base: true,
            distance: 1.2,
            stereo_width: 90.0,
            early_reflections: 110.0,
            reverb: 85.0,
            room_decay: 0.4,
            mic_color: 75.0,
        };
        let text = encode_config(&s, std::slice::from_ref(&p));
        let (s2, presets) = decode_config(&text).unwrap();
        assert_eq!(s, s2);
        assert_eq!(presets, vec![p]);
    }

    #[test]
    fn stereo_wav_and_mp3_roundtrip() {
        if ffmpeg().is_err() {
            return;
        }
        let dir = std::env::temp_dir().join(format!("bm-stereo-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let l: Vec<f64> = (0..SR).map(|i| (i as f64 * 0.05).sin() * 0.4).collect();
        let r: Vec<f64> = (0..SR).map(|i| (i as f64 * 0.07).sin() * 0.3).collect();
        let wav = dir.join("st.wav");
        let mp3 = dir.join("st.mp3");
        save_stereo(&wav, &l, &r).unwrap();
        save_stereo(&mp3, &l, &r).unwrap();
        let bytes = std::fs::read(&wav).unwrap();
        assert_eq!(u16::from_le_bytes([bytes[22], bytes[23]]), 2);
        let back = read_stereo(&wav).unwrap();
        assert_eq!(back.0.len(), SR);
        assert_eq!(back.1.len(), SR);
        assert!((back.0[500] - l[500]).abs() < 1e-3);
        assert!((back.1[500] - r[500]).abs() < 1e-3);
        let mp3back = read_stereo(&mp3).unwrap();
        assert!(mp3back.0.len() > SR - 2000 && mp3back.0.len() < SR + 2000);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn playback_intensity_ramps_instead_of_jumping() {
        let target = Arc::new(AtomicU32::new(1.0f32.to_bits()));
        let rate = SR as u32;
        let alpha = 1.0 - (-1.0 / (0.012 * rate as f32)).exp();
        let mut s = MixSource {
            dry: vec![0.0; 4410],
            wet: vec![1.0; 4410],
            pos: 0,
            channels: 1,
            rate,
            target: target.clone(),
            current: 0.0,
            alpha,
        };
        let first = s.next().unwrap();
        assert!(first > 0.0 && first < 0.01);
        target.store(0.0f32.to_bits(), Ordering::Relaxed);
        for _ in 0..441 {
            s.next();
        }
        let after_10ms = s.next().unwrap();
        assert!(after_10ms < 0.45);
    }

    #[test]
    fn spatial_mix_is_stereo_safe_and_bypasses_at_zero() {
        let voice: Vec<f64> = (0..SR)
            .map(|i| {
                let t = i as f64 / SR as f64;
                (190.0 * t * std::f64::consts::TAU).sin() * 0.35
                    + (relay_tone(t)) * 0.15
            })
            .collect();
        let bg: Vec<f64> = (0..SR * 2)
            .map(|i| (i as f64 * 0.012).sin() * 0.2)
            .collect();
        let (b, pos) = dsp::prepare(&voice, &bg, 0.0, false).unwrap();
        let len = b.len();
        let mut s = VrSettings::default();
        s.enabled = true;
        let (dry, wet) = build_spatial(&voice, &voice, &voice, &b, pos, len, 30.0, false, &s);
        assert_eq!(dry.l.len(), len);
        assert_eq!(wet.r.len(), len);
        let all: Vec<f64> = dry
            .l
            .iter()
            .chain(&dry.r)
            .chain(&wet.l)
            .chain(&wet.r)
            .copied()
            .collect();
        assert!(all.iter().all(|v| v.is_finite()));
        assert!(all.iter().fold(0.0f64, |m, v| m.max(v.abs())) <= 0.98 + 1e-9);
        assert_ne!(wet.l, wet.r);

        let old = dsp::mix(&dsp::place(&voice, len, pos), &b, 30.0, &[]);
        for i in 0..len {
            assert!((dry.l[i] - old[i]).abs() < 1e-9);
            assert!((dry.r[i] - old[i]).abs() < 1e-9);
        }
        let bypass = voiceroom::blend(&dry, &wet, 0.0);
        assert_eq!(bypass.l, dry.l);
        assert_eq!(bypass.r, dry.r);
    }

    fn relay_tone(t: f64) -> f64 {
        (610.0 * t * std::f64::consts::TAU).sin()
    }
}
