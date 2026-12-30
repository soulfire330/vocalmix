use crate::dsp::fftconvolve;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Preset {
    Selfie,
    Room,
    Custom,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub enabled: bool,
    pub preset: Preset,
    /// Reference base for HP/LP/tail/gain: false = Selfie, true = Room.
    pub room_base: bool,
    pub intensity: f32,
    pub distance: f32,
    pub stereo_width: f32,
    pub early_reflections: f32,
    pub reverb: f32,
    pub room_decay: f32,
    pub mic_color: f32,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: false,
            preset: Preset::Selfie,
            room_base: false,
            intensity: 65.0,
            distance: 0.6,
            stereo_width: 100.0,
            early_reflections: 100.0,
            reverb: 100.0,
            room_decay: 0.24,
            mic_color: 100.0,
        }
    }
}

impl Settings {
    pub fn select_preset(&mut self, preset: Preset) {
        match preset {
            Preset::Selfie => {
                self.room_base = false;
                self.distance = 0.6;
                self.stereo_width = 100.0;
                self.early_reflections = 100.0;
                self.reverb = 100.0;
                self.room_decay = 0.24;
                self.mic_color = 100.0;
            }
            Preset::Room => {
                self.room_base = true;
                self.distance = 0.6;
                self.stereo_width = 100.0;
                self.early_reflections = 100.0;
                self.reverb = 100.0;
                self.room_decay = 0.32;
                self.mic_color = 100.0;
            }
            Preset::Custom => {}
        }
        self.preset = preset;
    }

    pub fn touch_custom(&mut self) {
        if self.preset != Preset::Custom {
            self.preset = Preset::Custom;
        }
    }
}

#[derive(Clone, Debug)]
pub struct Stereo {
    pub l: Vec<f64>,
    pub r: Vec<f64>,
}

impl Stereo {
    fn empty() -> Self {
        Self {
            l: Vec::new(),
            r: Vec::new(),
        }
    }
}

#[derive(Clone, Copy)]
struct Biquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1: f64,
    z2: f64,
}

impl Biquad {
    fn new(b0: f64, b1: f64, b2: f64, a0: f64, a1: f64, a2: f64) -> Self {
        Self {
            b0: b0 / a0,
            b1: b1 / a0,
            b2: b2 / a0,
            a1: a1 / a0,
            a2: a2 / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    fn lowpass(sr: usize, freq: f64, q: f64) -> Self {
        let f = clamp_freq(sr, freq);
        let w0 = std::f64::consts::TAU * f / sr as f64;
        let (sin, cos) = w0.sin_cos();
        let alpha = sin / (2.0 * q);
        Self::new(
            (1.0 - cos) * 0.5,
            1.0 - cos,
            (1.0 - cos) * 0.5,
            1.0 + alpha,
            -2.0 * cos,
            1.0 - alpha,
        )
    }

    fn highpass(sr: usize, freq: f64, q: f64) -> Self {
        let f = clamp_freq(sr, freq);
        let w0 = std::f64::consts::TAU * f / sr as f64;
        let (sin, cos) = w0.sin_cos();
        let alpha = sin / (2.0 * q);
        Self::new(
            (1.0 + cos) * 0.5,
            -(1.0 + cos),
            (1.0 + cos) * 0.5,
            1.0 + alpha,
            -2.0 * cos,
            1.0 - alpha,
        )
    }

    fn peaking(sr: usize, freq: f64, q: f64, gain_db: f64) -> Self {
        let f = clamp_freq(sr, freq);
        let w0 = std::f64::consts::TAU * f / sr as f64;
        let (sin, cos) = w0.sin_cos();
        let alpha = sin / (2.0 * q);
        let a = 10f64.powf(gain_db / 40.0);
        Self::new(
            1.0 + alpha * a,
            -2.0 * cos,
            1.0 - alpha * a,
            1.0 + alpha / a,
            -2.0 * cos,
            1.0 - alpha / a,
        )
    }

    fn process(&mut self, x: f64) -> f64 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }
}

fn clamp_freq(sr: usize, freq: f64) -> f64 {
    let nyquist_safe = (sr as f64 * 0.47).max(10.0);
    freq.clamp(10.0, nyquist_safe)
}

fn shape_signal(input: &[f64], sr: usize, s: &Settings) -> Vec<f64> {
    let color = (s.mic_color / 100.0).clamp(0.0, 1.0) as f64;
    let d = s.distance.clamp(0.1, 5.0) as f64;
    let (hp, lp) = if s.room_base {
        (130.0, 9500.0)
    } else {
        (105.0, 11400.0)
    };
    let air = 1.0 / (1.0 + 0.16 * (d - 0.6).max(0.0));
    let mut hp_f = Biquad::highpass(sr, hp, 0.707);
    let mut lp_f = Biquad::lowpass(sr, lp * air, 0.707);
    let mut peak_f = Biquad::peaking(sr, 2600.0, 0.707, 1.3);
    let mut out = Vec::with_capacity(input.len());
    for &x in input {
        let y = peak_f.process(lp_f.process(hp_f.process(x)));
        out.push(x * (1.0 - color) + y * color);
    }
    out
}

fn make_ir(sr: usize, s: &Settings) -> [Vec<f64>; 2] {
    const TAPS: [(f64, f64, f64); 6] = [
        (3.7, 0.13, 0.16),
        (6.6, -0.37, 0.13),
        (9.4, 0.42, -0.10),
        (13.2, -0.24, 0.09),
        (17.6, 0.32, 0.075),
        (23.0, -0.41, -0.06),
    ];
    let f = sr as f64;
    let len = (f * 0.35).floor().max(1.0) as usize;
    let rt60 = (s.room_decay as f64).clamp(0.1, 1.2);
    let width = (s.stereo_width as f64 / 100.0).clamp(0.0, 1.5);
    let early = (s.early_reflections as f64 / 100.0).max(0.0);
    let reverb = (s.reverb as f64 / 100.0).max(0.0);
    let d = (s.distance as f64).clamp(0.1, 5.0);
    let delay_scale = 1.0 + 0.04 * (d - 0.6).max(0.0);
    let tail_energy = if s.room_base { 0.25 } else { 0.19 };

    let mut l_tail = vec![0.0; len];
    let mut r_tail = vec![0.0; len];
    let mut seed: u64 = 19;
    for ch in 0..2 {
        let h = if ch == 0 { &mut l_tail } else { &mut r_tail };
        for (i, sample) in h.iter_mut().enumerate() {
            let t = i as f64 / f;
            seed = (seed * 16807) % 2147483647;
            let noise = seed as f64 / 2147483647.0 - 0.5;
            let env = (-6.91 * t / rt60).exp();
            let fade_in = ((t - 0.012) * 120.0).clamp(0.0, 1.0);
            *sample = noise * env * fade_in;
        }
    }

    if (width - 1.0).abs() > 1e-12 {
        for i in 0..len {
            let mid = 0.5 * (l_tail[i] + r_tail[i]);
            let side = 0.5 * (l_tail[i] - r_tail[i]) * width;
            l_tail[i] = mid + side;
            r_tail[i] = mid - side;
        }
    }

    for h in [&mut l_tail, &mut r_tail] {
        let sum: f64 = h.iter().map(|x| x * x).sum();
        let scale = if sum > 1e-24 {
            tail_energy / sum.sqrt() * reverb
        } else {
            0.0
        };
        for x in h.iter_mut() {
            *x *= scale;
        }
    }

    for (ch, h) in [&mut l_tail, &mut r_tail].into_iter().enumerate() {
        let side = if ch == 0 { -1.0 } else { 1.0 };
        for &(ms, dt, gain) in &TAPS {
            let dt_eff = dt * width;
            let delay = ms * delay_scale + side * dt_eff;
            let idx = (delay * f / 1000.0).floor();
            if idx >= 0.0 && (idx as usize) < len {
                let amp = gain * early * (1.0 - side * dt_eff * 0.5);
                h[idx as usize] += amp;
            }
        }
    }

    [l_tail, r_tail]
}

fn distance_gains(distance: f32) -> (f64, f64) {
    let d = (distance as f64).clamp(0.1, 5.0);
    let direct = (0.6 / d).powf(0.25);
    let wet = (d / 0.6).powf(0.30);
    (direct, wet)
}

fn process_shaped(
    dry: &Stereo,
    shaped_l: &[f64],
    shaped_r: &[f64],
    wet_in_l: &[f64],
    wet_in_r: &[f64],
    sr: usize,
    s: &Settings,
    orig_energy: f64,
) -> Stereo {
    let n = dry.l.len().min(dry.r.len()).min(shaped_l.len());
    if n == 0 {
        return Stereo::empty();
    }
    let ir = make_ir(sr, s);
    let conv = |input: &[f64], ir_ch: &[f64]| -> Vec<f64> {
        if ir_ch.iter().all(|&x| x == 0.0) {
            return vec![0.0; n];
        }
        let mut out = fftconvolve(&input[..n], ir_ch);
        out.truncate(n);
        out
    };
    let wet_l = conv(wet_in_l, &ir[0]);
    let wet_r = conv(wet_in_r, &ir[1]);

    let (direct_gain, wet_dist) = distance_gains(s.distance);
    let base_reflection_gain = if s.room_base { 1.55 } else { 0.86 };
    let wet_gain = base_reflection_gain * wet_dist;

    let mut proc_l = vec![0.0; n];
    let mut proc_r = vec![0.0; n];
    let mut proc_energy = 0.0;
    let mut peak = 0.0f64;
    for i in 0..n {
        let l = direct_gain * shaped_l[i] + wet_gain * wet_l[i];
        let r = direct_gain * shaped_r[i] + wet_gain * wet_r[i];
        proc_l[i] = l;
        proc_r[i] = r;
        proc_energy += l * l + r * r;
        peak = peak.max(l.abs()).max(r.abs());
    }

    let mut k = if proc_energy <= 1e-24 || peak <= 1e-15 {
        1.0
    } else {
        (orig_energy / proc_energy).sqrt().min(0.98 / peak)
    };
    if !k.is_finite() {
        k = 1.0;
    }
    for i in 0..n {
        proc_l[i] *= k;
        proc_r[i] *= k;
        if !proc_l[i].is_finite() {
            proc_l[i] = 0.0;
        }
        if !proc_r[i].is_finite() {
            proc_r[i] = 0.0;
        }
    }
    Stereo {
        l: proc_l,
        r: proc_r,
    }
}

/// Returns (dry input, fully processed signal at 100% intensity).
pub fn render_stereo(l_in: &[f64], r_in: &[f64], sr: usize, s: &Settings) -> (Stereo, Stereo) {
    let n = l_in.len().min(r_in.len());
    if n == 0 || sr == 0 {
        return (Stereo::empty(), Stereo::empty());
    }
    let dry = Stereo {
        l: l_in[..n].to_vec(),
        r: r_in[..n].to_vec(),
    };
    let shaped_l = shape_signal(&l_in[..n], sr, s);
    let shaped_r = shape_signal(&r_in[..n], sr, s);
    let mut lp_l = Biquad::lowpass(sr, 6200.0, 0.707);
    let mut lp_r = Biquad::lowpass(sr, 6200.0, 0.707);
    let wet_in_l: Vec<f64> = shaped_l.iter().map(|&x| lp_l.process(x)).collect();
    let wet_in_r: Vec<f64> = shaped_r.iter().map(|&x| lp_r.process(x)).collect();
    let orig_energy: f64 = dry.l.iter().map(|x| x * x).sum::<f64>()
        + dry.r.iter().map(|x| x * x).sum::<f64>();
    let wet = process_shaped(
        &dry,
        &shaped_l,
        &shaped_r,
        &wet_in_l,
        &wet_in_r,
        sr,
        s,
        orig_energy,
    );
    (dry, wet)
}

/// Returns (dry input duplicated to stereo, fully processed signal at 100% intensity).
#[allow(dead_code)]
pub fn render_mono(x: &[f64], sr: usize, s: &Settings) -> (Stereo, Stereo) {
    if x.is_empty() || sr == 0 {
        return (Stereo::empty(), Stereo::empty());
    }
    let dry = Stereo {
        l: x.to_vec(),
        r: x.to_vec(),
    };
    let shaped = shape_signal(x, sr, s);
    let mut lp = Biquad::lowpass(sr, 6200.0, 0.707);
    let wet_in: Vec<f64> = shaped.iter().map(|&v| lp.process(v)).collect();
    let orig_energy = 2.0 * x.iter().map(|v| v * v).sum::<f64>();
    let wet = process_shaped(&dry, &shaped, &shaped, &wet_in, &wet_in, sr, s, orig_energy);
    (dry, wet)
}

pub fn blend(dry: &Stereo, wet: &Stereo, intensity: f32) -> Stereo {
    let m = (intensity / 100.0).clamp(0.0, 1.0) as f64;
    if m <= 0.0 {
        return dry.clone();
    }
    if (m - 1.0).abs() < 1e-12 {
        return wet.clone();
    }
    let n = dry.l.len().min(wet.l.len());
    let mut l = Vec::with_capacity(n);
    let mut r = Vec::with_capacity(n);
    for i in 0..n {
        l.push(dry.l[i] * (1.0 - m) + wet.l[i] * m);
        r.push(dry.r[i] * (1.0 - m) + wet.r[i] * m);
    }
    Stereo { l, r }
}

#[allow(dead_code)]
pub fn process_mono(x: &[f64], sr: usize, s: &Settings) -> Stereo {
    let (dry, wet) = render_mono(x, sr, s);
    blend(&dry, &wet, s.intensity)
}

#[allow(dead_code)]
pub fn process_stereo(l: &[f64], r: &[f64], sr: usize, s: &Settings) -> Stereo {
    let (dry, wet) = render_stereo(l, r, sr, s);
    blend(&dry, &wet, s.intensity)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(n: usize, sr: usize) -> Vec<f64> {
        (0..n)
            .map(|i| {
                let t = i as f64 / sr as f64;
                (180.0 * t * std::f64::consts::TAU).sin() * 0.4
                    + (420.0 * t * std::f64::consts::TAU).sin() * 0.2
            })
            .collect()
    }

    #[test]
    fn intensity_zero_is_exact_bypass() {
        let x = tone(4410, 44100);
        let mut s = Settings::default();
        s.intensity = 0.0;
        let out = process_mono(&x, 44100, &s);
        assert_eq!(out.l, x);
        assert_eq!(out.r, x);

        let r: Vec<f64> = x.iter().map(|v| -v * 0.5).collect();
        let out = process_stereo(&x, &r, 44100, &s);
        assert_eq!(out.l, x);
        assert_eq!(out.r, r);
    }

    #[test]
    fn mono_and_stereo_are_finite_and_unclipped() {
        let x = tone(22050, 44100);
        let s = Settings {
            enabled: true,
            intensity: 100.0,
            ..Default::default()
        };
        let out = process_mono(&x, 44100, &s);
        assert_eq!(out.l.len(), x.len());
        assert_eq!(out.r.len(), x.len());
        assert!(out.l.iter().chain(&out.r).all(|v| v.is_finite()));
        let peak = out
            .l
            .iter()
            .chain(&out.r)
            .fold(0.0f64, |m, v| m.max(v.abs()));
        assert!(peak <= 0.985, "peak={peak}");

        let st = process_stereo(&x, &x, 44100, &s);
        assert_eq!(st.l.len(), x.len());
        assert_eq!(st.r.len(), x.len());
        assert!(st.l.iter().chain(&st.r).all(|v| v.is_finite()));
    }

    #[test]
    fn processing_is_deterministic() {
        let x = tone(10000, 44100);
        let s = Settings {
            enabled: true,
            ..Default::default()
        };
        let a = process_mono(&x, 44100, &s);
        let b = process_mono(&x, 44100, &s);
        assert_eq!(a.l, b.l);
        assert_eq!(a.r, b.r);
    }

    #[test]
    fn silence_never_produces_nan() {
        let x = vec![0.0; 5000];
        let s = Settings {
            enabled: true,
            intensity: 100.0,
            ..Default::default()
        };
        let out = process_mono(&x, 44100, &s);
        assert!(out.l.iter().chain(&out.r).all(|v| *v == 0.0));
    }

    #[test]
    fn presets_differ_and_width_zero_is_mono_compatible() {
        let x = tone(44100, 44100);
        let mut selfie = Settings {
            enabled: true,
            intensity: 100.0,
            ..Default::default()
        };
        let mut room = selfie.clone();
        room.select_preset(Preset::Room);
        let a = process_mono(&x, 44100, &selfie);
        let b = process_mono(&x, 44100, &room);
        assert_ne!(a.l, b.l);

        selfie.stereo_width = 0.0;
        let mono = process_mono(&x, 44100, &selfie);
        assert_eq!(mono.l, mono.r);
        let downmix = mono.l;
        let orig = x;
        let rms = |v: &[f64]| (v.iter().map(|s| s * s).sum::<f64>() / v.len() as f64).sqrt();
        assert!(rms(&downmix) > 0.2 * rms(&orig));
    }

    #[test]
    fn highpass_removes_dc_and_low_sample_rates_do_not_panic() {
        let x = vec![0.5; 4410];
        let s = Settings {
            enabled: true,
            intensity: 100.0,
            reverb: 0.0,
            early_reflections: 0.0,
            ..Default::default()
        };
        let out = render_mono(&x, 44100, &s).1;
        assert!(out.l.last().unwrap().abs() < 0.02);
        let short = tone(1000, 8000);
        let out = process_stereo(&short, &short, 8000, &s);
        assert!(out.l.iter().chain(&out.r).all(|v| v.is_finite()));
    }

    #[test]
    fn distance_and_tail_controls_change_sound() {
        let x = tone(22050, 44100);
        let mut s = Settings {
            enabled: true,
            intensity: 100.0,
            ..Default::default()
        };
        let near = process_mono(&x, 44100, &s);
        s.distance = 5.0;
        let far = process_mono(&x, 44100, &s);
        assert_ne!(near.l, far.l);

        let mut no_reverb = s.clone();
        no_reverb.reverb = 0.0;
        no_reverb.early_reflections = 0.0;
        let dryish = process_mono(&x, 44100, &no_reverb);
        assert_ne!(dryish.l, far.l);
    }
}
