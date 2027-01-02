//! Mixed-radix-2/3 FFT, STFT/iSTFT, Hann-COLA chunking, and Catmull-Rom
//! stereo resampling for local ONNX dialogue isolation.
use std::f64::consts::PI;

#[derive(Clone, Debug)]
pub struct Stft {
    pub n_fft: usize,
    pub hop: usize,
    pub bins: usize,
    pub frames: usize,
    /// Layout: frame-major, `[frames][bins]` for real and imaginary parts.
    pub real: Vec<f32>,
    pub imag: Vec<f32>,
}

/// Periodic Hann window: `0.5 * (1 - cos(2*pi*n/N))` matching `torch.hann_window(N, periodic=True)`.
pub fn periodic_hann(n: usize) -> Vec<f32> {
    (0..n)
        .map(|i| (0.5 * (1.0 - (2.0 * PI * i as f64 / n as f64).cos())) as f32)
        .collect()
}

pub fn hann_l2_norm(window: &[f32]) -> f32 {
    window
        .iter()
        .map(|&w| f64::from(w) * f64::from(w))
        .sum::<f64>()
        .sqrt() as f32
}

/// In-place iterative radix-2 Cooley-Tukey complex FFT (power-of-two length).
fn fft_radix2(re: &mut [f64], im: &mut [f64], inverse: bool) {
    let n = re.len();
    debug_assert_eq!(n, im.len());
    debug_assert!(n.is_power_of_two());

    // Bit-reversal permutation.
    let mut j = 0usize;
    for i in 1..n {
        let mut bit = n >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j ^= bit;
        if i < j {
            re.swap(i, j);
            im.swap(i, j);
        }
    }

    let sign = if inverse { 1.0 } else { -1.0 };
    let mut len = 2usize;
    while len <= n {
        let half = len >> 1;
        let angle = sign * (2.0 * PI / len as f64);
        let wlen_re = angle.cos();
        let wlen_im = angle.sin();
        for start in (0..n).step_by(len) {
            let mut w_re = 1.0_f64;
            let mut w_im = 0.0_f64;
            for k in 0..half {
                let u = start + k;
                let v = u + half;
                let xr = re[v] * w_re - im[v] * w_im;
                let xi = re[v] * w_im + im[v] * w_re;
                let ur = re[u];
                let ui = im[u];
                re[u] = ur + xr;
                im[u] = ui + xi;
                re[v] = ur - xr;
                im[v] = ui - xi;
                let next_re = w_re * wlen_re - w_im * wlen_im;
                let next_im = w_re * wlen_im + w_im * wlen_re;
                w_re = next_re;
                w_im = next_im;
            }
        }
        len <<= 1;
    }

    if inverse {
        let inv = 1.0 / n as f64;
        for i in 0..n {
            re[i] *= inv;
            im[i] *= inv;
        }
    }
}

/// Complex FFT supporting power-of-two sizes (`2048`, `4096`) and `3 * 2^k` (`6144`).
pub fn fft_complex(re: &mut [f64], im: &mut [f64], inverse: bool) {
    let n = re.len();
    debug_assert_eq!(n, im.len());
    if n.is_power_of_two() {
        fft_radix2(re, im, inverse);
        return;
    }
    assert!(
        n.is_multiple_of(3) && (n / 3).is_power_of_two(),
        "Unsupported FFT length {n}; expected 2^k or 3 * 2^k"
    );
    let m = n / 3;
    let mut x0_re = vec![0.0; m];
    let mut x0_im = vec![0.0; m];
    let mut x1_re = vec![0.0; m];
    let mut x1_im = vec![0.0; m];
    let mut x2_re = vec![0.0; m];
    let mut x2_im = vec![0.0; m];
    for r in 0..m {
        x0_re[r] = re[3 * r];
        x0_im[r] = im[3 * r];
        x1_re[r] = re[3 * r + 1];
        x1_im[r] = im[3 * r + 1];
        x2_re[r] = re[3 * r + 2];
        x2_im[r] = im[3 * r + 2];
    }
    fft_radix2(&mut x0_re, &mut x0_im, inverse);
    fft_radix2(&mut x1_re, &mut x1_im, inverse);
    fft_radix2(&mut x2_re, &mut x2_im, inverse);

    let sign = if inverse { 1.0 } else { -1.0 };
    let w3_re = -0.5_f64;
    let w3_im = sign * (3.0_f64.sqrt() * 0.5);
    let w32_re = -0.5_f64;
    let w32_im = -w3_im;
    let scale = if inverse { 1.0 / 3.0 } else { 1.0 };

    for k in 0..m {
        let a1 = sign * (2.0 * PI * k as f64 / n as f64);
        let t1_re = a1.cos();
        let t1_im = a1.sin();
        let t2_re = t1_re * t1_re - t1_im * t1_im;
        let t2_im = 2.0 * t1_re * t1_im;

        let u0_r = x0_re[k];
        let u0_i = x0_im[k];
        let u1_r = x1_re[k] * t1_re - x1_im[k] * t1_im;
        let u1_i = x1_re[k] * t1_im + x1_im[k] * t1_re;
        let u2_r = x2_re[k] * t2_re - x2_im[k] * t2_im;
        let u2_i = x2_re[k] * t2_im + x2_im[k] * t2_re;

        re[k] = (u0_r + u1_r + u2_r) * scale;
        im[k] = (u0_i + u1_i + u2_i) * scale;

        let v1_r = u1_r * w3_re - u1_i * w3_im;
        let v1_i = u1_r * w3_im + u1_i * w3_re;
        let v2_r = u2_r * w32_re - u2_i * w32_im;
        let v2_i = u2_r * w32_im + u2_i * w32_re;
        re[k + m] = (u0_r + v1_r + v2_r) * scale;
        im[k + m] = (u0_i + v1_i + v2_i) * scale;

        let q1_r = u1_r * w32_re - u1_i * w32_im;
        let q1_i = u1_r * w32_im + u1_i * w32_re;
        let q2_r = u2_r * w3_re - u2_i * w3_im;
        let q2_i = u2_r * w3_im + u2_i * w3_re;
        re[k + 2 * m] = (u0_r + q1_r + q2_r) * scale;
        im[k + 2 * m] = (u0_i + q1_i + q2_i) * scale;
    }
}

/// Center reflection padding matching `torch.nn.functional.pad(..., (pad, pad), mode="reflect")`.
fn reflect_pad(signal: &[f32], pad: usize) -> Vec<f32> {
    let n = signal.len();
    if n == 0 {
        return vec![0.0; pad * 2];
    }
    let mut out = vec![0.0; n + 2 * pad];
    if n == 1 {
        out.fill(signal[0]);
        return out;
    }
    let period = 2 * (n - 1);
    let reflect_idx = |pos: isize| -> usize {
        let mut r = pos.rem_euclid(period as isize) as usize;
        if r >= n {
            r = period - r;
        }
        r
    };
    for i in 0..pad {
        out[i] = signal[reflect_idx(i as isize - pad as isize)];
    }
    out[pad..pad + n].copy_from_slice(signal);
    for i in 0..pad {
        out[pad + n + i] = signal[reflect_idx((n + i) as isize)];
    }
    out
}

/// Forward centered STFT using periodic Hann window and reflection padding.
/// When `normalized` is `true`, matches `torchaudio.transforms.Spectrogram(normalized=True)`.
pub fn stft_centered(signal: &[f32], n_fft: usize, hop: usize, normalized: bool) -> Stft {
    let pad = n_fft / 2;
    let padded = reflect_pad(signal, pad);
    let frames = if padded.len() < n_fft {
        0
    } else {
        1 + (padded.len() - n_fft) / hop
    };
    let bins = n_fft / 2 + 1;
    let window = periodic_hann(n_fft);
    let inv_norm = if normalized {
        1.0 / hann_l2_norm(&window)
    } else {
        1.0
    };

    let mut real = vec![0.0_f32; frames * bins];
    let mut imag = vec![0.0_f32; frames * bins];
    let mut re = vec![0.0_f64; n_fft];
    let mut im = vec![0.0_f64; n_fft];

    for t in 0..frames {
        let offset = t * hop;
        for i in 0..n_fft {
            re[i] = f64::from(padded[offset + i] * window[i]);
            im[i] = 0.0;
        }
        fft_complex(&mut re, &mut im, false);
        let row = t * bins;
        for k in 0..bins {
            real[row + k] = (re[k] * f64::from(inv_norm)) as f32;
            imag[row + k] = (im[k] * f64::from(inv_norm)) as f32;
        }
    }

    Stft {
        n_fft,
        hop,
        bins,
        frames,
        real,
        imag,
    }
}

/// Inverse centered STFT returning `target_len` samples.
pub fn istft_centered(stft: &Stft, target_len: usize, normalized: bool) -> Vec<f32> {
    let n_fft = stft.n_fft;
    let hop = stft.hop;
    let bins = stft.bins;
    let frames = stft.frames;
    if frames == 0 || target_len == 0 {
        return vec![0.0; target_len];
    }

    let window = periodic_hann(n_fft);
    let win_scale = if normalized {
        f64::from(hann_l2_norm(&window))
    } else {
        1.0
    };
    let padded_len = n_fft + (frames - 1) * hop;
    let mut out = vec![0.0_f64; padded_len];
    let mut denom = vec![0.0_f64; padded_len];
    let mut re = vec![0.0_f64; n_fft];
    let mut im = vec![0.0_f64; n_fft];

    for t in 0..frames {
        let row = t * bins;
        re[0] = f64::from(stft.real[row]) * win_scale;
        im[0] = 0.0;
        let nyq = n_fft / 2;
        for k in 1..nyq {
            let r = f64::from(stft.real[row + k]) * win_scale;
            let ii = f64::from(stft.imag[row + k]) * win_scale;
            re[k] = r;
            im[k] = ii;
            re[n_fft - k] = r;
            im[n_fft - k] = -ii;
        }
        re[nyq] = f64::from(stft.real[row + nyq]) * win_scale;
        im[nyq] = 0.0;

        fft_complex(&mut re, &mut im, true);
        let offset = t * hop;
        for i in 0..n_fft {
            let w = f64::from(window[i]);
            out[offset + i] += re[i] * w;
            denom[offset + i] += w * w;
        }
    }

    let pad = n_fft / 2;
    let mut result = vec![0.0_f32; target_len];
    for (i, dst) in result.iter_mut().enumerate() {
        let src = pad + i;
        if src < padded_len && denom[src] > 1e-11 {
            *dst = (out[src] / denom[src]) as f32;
        }
    }
    result
}

/// Process a mono signal in overlapping chunks using a 50% periodic Hann COLA
/// window so every original sample `0..n` sits under exact unity gain sum.
pub fn process_bandit_chunked(
    signal: &[f32],
    chunk_samples: usize,
    hop_samples: usize,
    unchunked_limit: usize,
    mut run_chunk: impl FnMut(&[f32], usize, usize) -> anyhow::Result<Vec<f32>>,
) -> anyhow::Result<Vec<f32>> {
    let n = signal.len();
    if n == 0 {
        return Ok(Vec::new());
    }
    if n <= unchunked_limit {
        return run_chunk(signal, 0, 1);
    }
    debug_assert_eq!(chunk_samples, hop_samples * 2);

    // Front pad by `hop_samples` so sample 0 aligns with the peak of window 1,
    // giving exact w[k] + w[k + hop] == 1.0 over every sample in [0, n).
    let front_pad = hop_samples;
    let min_end = front_pad + n + hop_samples;
    let n_chunks = (min_end.saturating_sub(chunk_samples)).div_ceil(hop_samples) + 1;
    let total_padded = (n_chunks - 1) * hop_samples + chunk_samples;
    let end_pad = total_padded - front_pad - n;

    let mut padded = vec![0.0_f32; total_padded];
    let period = if n > 1 { 2 * (n - 1) } else { 1 };
    let reflect = |pos: isize| -> usize {
        if n == 1 {
            0
        } else {
            let mut r = pos.rem_euclid(period as isize) as usize;
            if r >= n {
                r = period - r;
            }
            r
        }
    };
    for i in 0..front_pad {
        padded[i] = signal[reflect(i as isize - front_pad as isize)];
    }
    padded[front_pad..front_pad + n].copy_from_slice(signal);
    for i in 0..end_pad {
        padded[front_pad + n + i] = signal[reflect((n + i) as isize)];
    }

    let cola = periodic_hann(chunk_samples);
    let mut accum = vec![0.0_f32; total_padded];
    for c in 0..n_chunks {
        let start = c * hop_samples;
        let out = run_chunk(&padded[start..start + chunk_samples], c, n_chunks)?;
        for i in 0..chunk_samples {
            accum[start + i] += out[i] * cola[i];
        }
    }
    Ok(accum[front_pad..front_pad + n].to_vec())
}

/// Resample interleaved stereo audio `[f32; 2]` from `src_rate` to `dst_rate`
/// producing exactly `target_len` frames via Catmull-Rom cubic interpolation.
pub fn resample_stereo(
    input: &[[f32; 2]],
    src_rate: u32,
    dst_rate: u32,
    target_len: usize,
) -> Vec<[f32; 2]> {
    if target_len == 0 || input.is_empty() {
        return vec![[0.0, 0.0]; target_len];
    }
    if src_rate == dst_rate && input.len() == target_len {
        return input.to_vec();
    }
    let ratio = f64::from(src_rate) / f64::from(dst_rate);
    let max_idx = (input.len() - 1) as isize;
    let sample_at =
        |idx: isize, ch: usize| -> f64 { f64::from(input[idx.clamp(0, max_idx) as usize][ch]) };
    let mut out = Vec::with_capacity(target_len);
    for i in 0..target_len {
        let pos = i as f64 * ratio;
        let base = pos.floor() as isize;
        let t = pos - base as f64;
        let t2 = t * t;
        let t3 = t2 * t;
        let mut frame = [0.0_f32; 2];
        for (ch, slot) in frame.iter_mut().enumerate() {
            let p0 = sample_at(base - 1, ch);
            let p1 = sample_at(base, ch);
            let p2 = sample_at(base + 1, ch);
            let p3 = sample_at(base + 2, ch);
            let v = 0.5
                * ((2.0 * p1)
                    + (-p0 + p2) * t
                    + (2.0 * p0 - 5.0 * p1 + 4.0 * p2 - p3) * t2
                    + (-p0 + 3.0 * p1 - 3.0 * p2 + p3) * t3);
            *slot = v as f32;
        }
        out.push(frame);
    }
    out
}
