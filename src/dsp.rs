use rustfft::{num_complex::Complex, FftPlanner};

pub const SR: usize = 44100;
pub const MODES: [(&str, i32, bool); 4] = [
    ("Light", 40, false),
    ("Medium", 30, false),
    ("Strong", 20, false),
    ("Room", 30, true),
];

pub fn rms(y: &[f64]) -> f64 {
    (y.iter().map(|v| v * v).sum::<f64>() / y.len() as f64).sqrt()
}

pub fn prepare(v: &[f64], n: &[f64], offset: f64, clean: bool) -> Result<(Vec<f64>, usize), String> {
    let start = (offset * SR as f64).round();
    if start < 0.0 || start as usize + SR / 10 > n.len() {
        return Err("Уменьши отступ от начала фона".into());
    }
    let start = start as usize;
    let source = &n[start..];
    // длина микса = максимум из голоса и фона после отступа; голос ложится по центру фона
    let (mut b, voice_pos) = if source.len() >= v.len() {
        (source.to_vec(), (source.len() - v.len()) / 2)
    } else if n.len() < v.len() + start {
        let a = source;
        let w = (SR / 10).min(a.len() / 4);
        let mut lp = Vec::with_capacity(a.len());
        lp.extend_from_slice(&a[..a.len() - w]);
        for i in 0..w {
            let f = i as f64 / w as f64;
            lp.push(a[a.len() - w + i] * (1.0 - f) + a[i] * f);
        }
        let mut b = lp.clone();
        let tail = &lp[w..];
        let need = v.len() - lp.len();
        for i in 0..need {
            b.push(tail[i % tail.len()]);
        }
        (b, 0)
    } else {
        (source[..v.len()].to_vec(), 0)
    };
    if clean {
        let k = SR / 10;
        let windows = b.len().div_ceil(k);
        let peaks: Vec<f64> = (0..windows)
            .map(|j| {
                let lo = j * k;
                let hi = (lo + k).min(b.len());
                b[lo..hi].iter().fold(0.0f64, |m, x| m.max(x.abs()))
            })
            .collect();
        let mut sorted = peaks.clone();
        sorted.sort_by(|a, c| a.partial_cmp(c).unwrap());
        let m = sorted.len();
        let median = if m % 2 == 1 {
            sorted[m / 2]
        } else {
            (sorted[m / 2 - 1] + sorted[m / 2]) / 2.0
        };
        let threshold = (median * 4.0).max(1e-7);
        for (j, &p) in peaks.iter().enumerate() {
            if p > threshold {
                let c = (j * k + k / 2) as isize;
                let lo = (c - 7056).max(0) as usize;
                let hi = ((c + 7057) as usize).min(b.len());
                for (i, x) in b.iter_mut().enumerate().take(hi).skip(lo) {
                    let d = (i as isize - c).unsigned_abs() as f64 / SR as f64;
                    let g = if d < 0.09 {
                        0.19
                    } else if d >= 0.16 {
                        1.0
                    } else {
                        0.19 + (d - 0.09) / 0.07 * 0.81
                    };
                    *x *= g;
                }
            }
        }
    }
    let w = SR / 40;
    for i in 0..w.min(b.len()) {
        b[i] *= i as f64 / w as f64;
    }
    for i in 0..w.min(b.len()) {
        let idx = b.len() - 1 - i;
        b[idx] *= i as f64 / w as f64;
    }
    if rms(&b) < 1e-8 {
        return Err("В этом отрезке фона тишина. Измени отступ.".into());
    }
    let l = active_rms(v);
    let target = l / rms(&b);
    for x in &mut b {
        *x *= target;
    }
    Ok((b, voice_pos))
}

pub fn place(v: &[f64], len: usize, pos: usize) -> Vec<f64> {
    let mut out = vec![0.0; len];
    let end = (pos + v.len()).min(len);
    out[pos..end].copy_from_slice(&v[..end - pos]);
    out
}

fn active_rms(v: &[f64]) -> f64 {
    let mut power = Vec::with_capacity(v.len() / 882 + 1);
    for chunk in v.chunks(882) {
        let p = chunk.iter().map(|x| x * x).sum::<f64>() / 882.0;
        power.push(p);
    }
    let max = power.iter().fold(0.0f64, |m, &p| m.max(p));
    let threshold = (10f64.powf(-48.0 / 10.0)).min(max * 0.01);
    let active: Vec<f64> = power.iter().copied().filter(|&p| p > threshold).collect();
    let active = if active.is_empty() { &power } else { &active };
    (active.iter().sum::<f64>() / active.len() as f64).sqrt()
}

struct Rng(u64);
impl Rng {
    fn next_f64(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x9E3779B97F4A7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D049BB133111EB);
        z ^= z >> 31;
        (z >> 11) as f64 / (1u64 << 53) as f64
    }
    fn normal(&mut self) -> f64 {
        let u1 = self.next_f64().max(1e-300);
        let u2 = self.next_f64();
        (-2.0 * u1.ln()).sqrt() * (std::f64::consts::TAU * u2).cos()
    }
}

pub fn room(v: &[f64]) -> Vec<f64> {
    let len = (0.36 * SR as f64) as usize;
    let mut rng = Rng(3);
    let noise: Vec<f64> = (0..len).map(|_| rng.normal()).collect();
    // Butterworth 2nd order lowpass at 5600 Hz, bilinear transform as scipy butter
    let k = (std::f64::consts::PI * 5600.0 / SR as f64).tan();
    let s2 = 2f64.sqrt();
    let norm = 1.0 + s2 * k + k * k;
    let b0 = k * k / norm;
    let b1 = 2.0 * b0;
    let b2 = b0;
    let a1 = 2.0 * (k * k - 1.0) / norm;
    let a2 = (1.0 - s2 * k + k * k) / norm;
    let (mut z1, mut z2) = (0.0, 0.0);
    let mut ir = Vec::with_capacity(len);
    for (i, x) in noise.into_iter().enumerate() {
        let y = b0 * x + z1;
        z1 = b1 * x - a1 * y + z2;
        z2 = b2 * x - a2 * y;
        let u = i as f64 / SR as f64;
        let mut w = if u < 0.012 { 0.0 } else { y * (-6.91 * u / 0.29).exp() };
        for &(ms, amp) in &[(13.0, 4.0), (19.0, -3.0), (26.0, 2.0), (35.0, 2.0)] {
            if (ms * SR as f64 / 1000.0).round() as usize == i {
                w += amp;
            }
        }
        ir.push(w);
    }
    let mut wet = fftconvolve(v, &ir);
    wet.truncate(v.len());
    let scale = 0.058 * rms(v) / rms(&wet);
    for x in &mut wet {
        *x *= scale;
    }
    wet
}

pub(crate) fn fftconvolve(a: &[f64], b: &[f64]) -> Vec<f64> {
    let n = (a.len() + b.len() - 1).next_power_of_two();
    let mut fa = vec![Complex::new(0.0, 0.0); n];
    let mut fb = vec![Complex::new(0.0, 0.0); n];
    for (i, &x) in a.iter().enumerate() {
        fa[i].re = x;
    }
    for (i, &x) in b.iter().enumerate() {
        fb[i].re = x;
    }
    let mut planner = FftPlanner::<f64>::new();
    let fwd = planner.plan_fft_forward(n);
    let inv = planner.plan_fft_inverse(n);
    fwd.process(&mut fa);
    fwd.process(&mut fb);
    for i in 0..n {
        fa[i] *= fb[i];
    }
    inv.process(&mut fa);
    fa.iter().map(|c| c.re / n as f64).collect()
}

pub fn mix(v: &[f64], b: &[f64], db: f64, wet: &[f64]) -> Vec<f64> {
    let gain = 10f64.powf(-db / 20.0);
    let mut y: Vec<f64> = (0..v.len())
        .map(|i| {
            let w = if i < wet.len() { wet[i] } else { 0.0 };
            v[i] + b[i] * gain + w
        })
        .collect();
    let peak = y.iter().fold(0.0f64, |m, x| m.max(x.abs()));
    let scale = (peak / 0.97).max(1.0);
    if scale > 1.0 {
        for x in &mut y {
            *x /= scale;
        }
    }
    y
}

fn wav_header(channels: u16, data_len: usize) -> Vec<u8> {
    let block = channels as u32 * 2;
    let mut out = Vec::with_capacity(44 + data_len);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&((36 + data_len) as u32).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&(SR as u32).to_le_bytes());
    out.extend_from_slice(&((SR as u32) * block).to_le_bytes());
    out.extend_from_slice(&(block as u16).to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data_len as u32).to_le_bytes());
    out
}

fn pcm16(v: f64) -> [u8; 2] {
    ((v * 32767.0).round().clamp(-32768.0, 32767.0) as i16).to_le_bytes()
}

pub fn wav_bytes(y: &[f64]) -> Vec<u8> {
    let data: Vec<u8> = y.iter().flat_map(|v| pcm16(*v)).collect();
    let mut out = wav_header(1, data.len());
    out.extend_from_slice(&data);
    out
}

pub fn wav_bytes_stereo(l: &[f64], r: &[f64]) -> Vec<u8> {
    let n = l.len().min(r.len());
    let mut data = Vec::with_capacity(n * 4);
    for i in 0..n {
        data.extend_from_slice(&pcm16(l[i]));
        data.extend_from_slice(&pcm16(r[i]));
    }
    let mut out = wav_header(2, data.len());
    out.extend_from_slice(&data);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn voice(n: usize) -> Vec<f64> {
        (0..n).map(|i| (i as f64 * 0.05).sin() * 0.5).collect()
    }
    fn bg(n: usize, amp: f64) -> Vec<f64> {
        (0..n).map(|i| (i as f64 * 0.01).sin() * amp).collect()
    }

    #[test]
    fn prepare_slices_and_matches_voice_rms() {
        let v = voice(SR);
        let n = bg(SR * 3, 0.3);
        let (b, pos) = prepare(&v, &n, 1.0, false).unwrap();
        assert_eq!(b.len(), SR * 2);
        assert_eq!(pos, SR / 2);
        let g = b[5000] / n[SR + 5000];
        assert!((b[30000] - n[SR + 30000] * g).abs() < 1e-9);
        assert!((rms(&b) - active_rms(&v)).abs() < 1e-6);
    }

    #[test]
    fn prepare_loops_short_background() {
        let v = voice(SR * 2);
        let n = bg(SR, 0.3);
        let (b, pos) = prepare(&v, &n, 0.0, false).unwrap();
        assert_eq!(b.len(), v.len());
        assert_eq!(pos, 0);
        assert!(b.iter().all(|x| x.is_finite()));
    }

    #[test]
    fn prepare_rejects_bad_offset_and_silence() {
        let v = voice(SR);
        let n = bg(SR * 2, 0.3);
        assert!(prepare(&v, &n, -1.0, false).is_err());
        assert!(prepare(&v, &n, 1.95, false).is_err());
        assert!(prepare(&v, &bg(SR * 2, 0.0), 0.0, false).is_err());
    }

    #[test]
    fn long_background_keeps_voice_in_the_middle() {
        let v = voice(SR);
        let n = bg(SR * 3, 0.3);
        let (b, pos) = prepare(&v, &n, 0.0, false).unwrap();
        assert_eq!(b.len(), SR * 3);
        assert_eq!(pos, SR);
        let placed = place(&v, b.len(), pos);
        assert_eq!(&placed[SR..SR * 2], &v[..]);
        assert!(placed[..SR].iter().all(|&x| x == 0.0));
        assert!(placed[SR * 2..].iter().all(|&x| x == 0.0));
    }

    #[test]
    fn clean_attenuates_spike() {
        let mut n = bg(SR * 3, 0.1);
        for x in &mut n[5000..9410] {
            *x = 1.0;
        }
        let (b, _) = prepare(&voice(SR), &n, 0.0, true).unwrap();
        let (b_plain, _) = prepare(&voice(SR), &n, 0.0, false).unwrap();
        let mid = 7205;
        assert!(b[mid].abs() < b_plain[mid].abs() * 0.3);
    }

    #[test]
    fn room_has_expected_length_and_rms() {
        let v = voice(SR);
        let w = room(&v);
        assert_eq!(w.len(), v.len());
        assert!((rms(&w) - 0.058 * rms(&v)).abs() < 1e-9);
        assert!(w.iter().all(|x| x.is_finite()));
    }

    #[test]
    fn room_mix_keeps_voice_aligned_in_long_background() {
        let v = voice(SR);
        let n = bg(SR * 3, 0.3);
        let (b, pos) = prepare(&v, &n, 0.0, false).unwrap();
        let wet = place(&room(&v), b.len(), pos);
        let y = mix(&place(&v, b.len(), pos), &b, 30.0, &wet);
        let base = mix(&vec![0.0; b.len()], &b, 30.0, &[]);
        assert_eq!(y.len(), SR * 3);
        assert!(y[..SR - 2000].iter().zip(&base).all(|(a, c)| (a - c).abs() < 1e-6));
        assert!(y[SR + 1000..SR * 2].iter().zip(&base).any(|(a, c)| (a - c).abs() > 1e-3));
    }

    #[test]
    fn mix_scales_on_overload() {
        let v = voice(SR);
        let b: Vec<f64> = v.iter().map(|x| x * 4.0).collect();
        let y = mix(&v, &b, -30.0, &[]);
        let peak = y.iter().fold(0.0f64, |m, x| m.max(x.abs()));
        assert!(peak <= 0.97 + 1e-9);
        let quiet = mix(&voice(1000), &vec![0.0; 1000], 30.0, &[]);
        assert!((quiet[10].abs() - voice(1000)[10].abs()).abs() < 1e-12);
    }

    #[test]
    fn wav_header_and_samples() {
        let bytes = wav_bytes(&[0.0, 1.0, -1.0]);
        assert_eq!(&bytes[..4], b"RIFF");
        assert_eq!(&bytes[8..12], b"WAVE");
        assert_eq!(bytes.len(), 44 + 6);
        assert_eq!(i16::from_le_bytes([bytes[44], bytes[45]]), 0);
        assert_eq!(i16::from_le_bytes([bytes[46], bytes[47]]), 32767);
        assert_eq!(i16::from_le_bytes([bytes[48], bytes[49]]), -32767);
    }
}
