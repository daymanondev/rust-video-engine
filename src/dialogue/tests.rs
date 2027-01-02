use super::{
    cache::{clear_cache_in, dialogue_cache_path, is_cache_wav, prune_cache_in},
    models::ort_library_path,
    ort::OrtSessionHandle,
    preview_window,
    stft::{istft_centered, process_bandit_chunked, resample_stereo, stft_centered},
    write_stereo_wav_48k,
};
use crate::timeline::Clip;
use anyhow::Result;
use std::{collections::HashSet, f64::consts::PI, fs, path::Path};

#[test]
fn stft_istft_round_trip_for_2048_and_6144() {
    for &(n_fft, hop, normalized) in &[(2048usize, 512usize, true), (6144usize, 1024usize, false)] {
        let len = n_fft * 3 + 123;
        let signal: Vec<f32> = (0..len)
            .map(|i| {
                let t = i as f64 / 48_000.0;
                (0.4 * (2.0 * PI * 440.0 * t).sin() + 0.2 * (2.0 * PI * 1337.0 * t).cos()) as f32
            })
            .collect();
        let spec = stft_centered(&signal, n_fft, hop, normalized);
        let recon = istft_centered(&spec, len, normalized);
        assert_eq!(recon.len(), len);
        let max_err = signal
            .iter()
            .zip(&recon)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0_f32, f32::max);
        assert!(
            max_err < 1e-5,
            "n_fft={n_fft} normalized={normalized} max_err={max_err}"
        );
    }
}

#[test]
fn bandit_hann_cola_chunking_has_unity_gain_across_seams() -> Result<()> {
    let len = 1000;
    let signal: Vec<f32> = (0..len).map(|i| ((i as f64 * 0.11).sin()) as f32).collect();
    let out = process_bandit_chunked(&signal, 200, 100, 300, |chunk, _, _| Ok(chunk.to_vec()))?;
    assert_eq!(out.len(), len);
    let max_err = signal
        .iter()
        .zip(&out)
        .map(|(a, b)| (a - b).abs())
        .fold(0.0_f32, f32::max);
    assert!(max_err < 1e-5, "COLA max_err={max_err}");
    Ok(())
}

#[test]
fn stereo_resampler_preserves_exact_length_and_sine_fidelity() {
    let n = 48_000;
    let input: Vec<[f32; 2]> = (0..n)
        .map(|i| {
            let t = i as f64 / 48_000.0;
            let s = (0.5 * (2.0 * PI * 500.0 * t).sin()) as f32;
            [s, -s]
        })
        .collect();
    let down = resample_stereo(&input, 48_000, 44_100, 44_100);
    assert_eq!(down.len(), 44_100);
    let up = resample_stereo(&down, 44_100, 48_000, n);
    assert_eq!(up.len(), n);
    let max_err = input[16..n - 16]
        .iter()
        .zip(&up[16..n - 16])
        .map(|(a, b)| (a[0] - b[0]).abs().max((a[1] - b[1]).abs()))
        .fold(0.0_f32, f32::max);
    assert!(max_err < 0.01, "resampler max_err={max_err}");
}

#[test]
fn preview_window_anchors_and_shifts_near_clip_end() {
    let clip = Clip {
        path: "a.mp4".into(),
        at: 100,
        source: 0,
        length: 600,
        gain: 1.0,
        muted: false,
        opacity: 1.0,
        rect: [0.0, 0.0, 1.0, 1.0],
        turn: 0,
        audio_only: false,
        dialogue: false,
        envelope: Vec::new(),
    };
    assert_eq!(preview_window(&clip, 150, 10.0, 30.0), (150, 450));
    assert_eq!(preview_window(&clip, 690, 10.0, 30.0), (400, 700));
    assert_eq!(preview_window(&clip, 100, 60.0, 30.0), (100, 700));
}

#[test]
fn cache_key_pruning_protection_and_wav_round_trip() -> Result<()> {
    use super::{PublishedWavs, read_cached_wav_48k, write_wav_48k_internal};
    use std::time::{Duration, SystemTime};

    let dir = tempfile::tempdir()?;
    let k1 = dialogue_cache_path(dir.path(), Path::new("/a.mp4"), 100, 1, 0, 48_000, "m1");
    let k2 = dialogue_cache_path(dir.path(), Path::new("/a.mp4"), 100, 1, 0, 48_000, "m1");
    let k3 = dialogue_cache_path(dir.path(), Path::new("/a.mp4"), 100, 1, 0, 48_000, "m2");
    assert_eq!(k1, k2);
    assert_ne!(k1, k3);
    assert!(is_cache_wav(&k1));
    assert!(!is_cache_wav(&dir.path().join("unrelated.wav")));

    let sample = vec![[0.25, -0.5], [0.0, 0.75], [-0.125, 0.125]];
    write_wav_48k_internal(&k1, &sample, Some(-9.75))?;
    let (back, meta_in_db) = read_cached_wav_48k(&k1)?;
    assert_eq!(meta_in_db, Some(-9.75));
    assert_eq!(back.len(), sample.len());
    for (a, b) in sample.iter().zip(&back) {
        assert!((a[0] - b[0]).abs() < 1e-4 && (a[1] - b[1]).abs() < 1e-4);
    }

    // Published WAV strips internal `rved` chunk and rolls back when uncommitted.
    let stripped = dir.path().join("stripped.wav");
    {
        let mut wavs = PublishedWavs::default();
        let published = wavs.publish_noclobber(&k1, &stripped)?;
        assert_eq!(
            fs::metadata(&published)?.len(),
            44 + sample.len() as u64 * 4
        );
        assert_eq!(read_cached_wav_48k(&published)?.1, None);
    }
    assert!(
        !stripped.exists(),
        "uncommitted PublishedWavs must roll back"
    );

    let unmanaged = dir.path().join("keep-me.wav");
    fs::write(&unmanaged, vec![0u8; 64])?;
    // Protect by aliased directory prefix (matching filename, as on macOS /var vs /private/var).
    let mut protected = HashSet::new();
    protected.insert(Path::new("/aliased-prefix").join(k1.file_name().unwrap()));
    write_stereo_wav_48k(&k3, &vec![[0.0, 0.0]; 128])?;
    let k4 = dialogue_cache_path(dir.path(), Path::new("/a.mp4"), 100, 1, 0, 48_000, "m3");
    write_stereo_wav_48k(&k4, &vec![[0.0, 0.0]; 128])?;
    // Make k3 newer than k4 so LRU pruning evicts k4 first.
    let older = SystemTime::now() - Duration::from_secs(60);
    fs::OpenOptions::new()
        .write(true)
        .open(&k4)?
        .set_modified(older)?;
    let removed = prune_cache_in(dir.path(), 700, &protected)?;
    assert_eq!(removed, 1);
    assert!(k1.is_file());
    assert!(
        k3.is_file(),
        "more recently modified entry must survive LRU"
    );
    assert!(!k4.exists(), "oldest entry must be evicted first");
    assert!(unmanaged.is_file());
    assert_eq!(clear_cache_in(dir.path())?, 2);
    assert!(unmanaged.is_file());
    Ok(())
}

#[test]
fn ort_c_api_runs_embedded_mul_model() -> Result<()> {
    if ort_library_path().is_err() {
        return Ok(());
    }
    // Official ONNX Runtime `mul_1.onnx` test fixture (X: [3, 2], W: [1..6], Y = X * W).
    let mul_onnx: &[u8] = &[
        0x08, 0x03, 0x12, 0x06, 0x63, 0x68, 0x65, 0x6e, 0x74, 0x61, 0x3a, 0x70, 0x0a, 0x15, 0x0a,
        0x01, 0x58, 0x0a, 0x01, 0x57, 0x12, 0x01, 0x59, 0x1a, 0x05, 0x6d, 0x75, 0x6c, 0x5f, 0x31,
        0x22, 0x03, 0x4d, 0x75, 0x6c, 0x12, 0x08, 0x6d, 0x75, 0x6c, 0x20, 0x74, 0x65, 0x73, 0x74,
        0x2a, 0x23, 0x08, 0x03, 0x08, 0x02, 0x10, 0x01, 0x22, 0x18, 0x00, 0x00, 0x80, 0x3f, 0x00,
        0x00, 0x00, 0x40, 0x00, 0x00, 0x40, 0x40, 0x00, 0x00, 0x80, 0x40, 0x00, 0x00, 0xa0, 0x40,
        0x00, 0x00, 0xc0, 0x40, 0x42, 0x01, 0x57, 0x5a, 0x13, 0x0a, 0x01, 0x58, 0x12, 0x0e, 0x0a,
        0x0c, 0x08, 0x01, 0x12, 0x08, 0x0a, 0x02, 0x08, 0x03, 0x0a, 0x02, 0x08, 0x02, 0x62, 0x13,
        0x0a, 0x01, 0x59, 0x12, 0x0e, 0x0a, 0x0c, 0x08, 0x01, 0x12, 0x08, 0x0a, 0x02, 0x08, 0x03,
        0x0a, 0x02, 0x08, 0x02, 0x42, 0x04, 0x0a, 0x00, 0x10, 0x07,
    ];
    let dir = tempfile::tempdir()?;
    let model_path = dir.path().join("mul_1.onnx");
    fs::write(&model_path, mul_onnx)?;
    let sess = OrtSessionHandle::open(&model_path, false, 1)?;
    assert_eq!(sess.input_shape(), &[3, 2]);
    let mut input = vec![1.0_f32, 2.0, 3.0, 4.0, 5.0, 6.0];
    let (dims, out) = sess.run_f32(&[3, 2], &mut input)?;
    assert_eq!(dims, vec![3, 2]);
    assert_eq!(out, vec![1.0, 4.0, 9.0, 16.0, 25.0, 36.0]);
    Ok(())
}
