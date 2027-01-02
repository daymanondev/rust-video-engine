use crate::{
    decode::{self, Decoder, Frame},
    gpu::{self, Gpu},
};
use anyhow::{Context, Result, ensure};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{BufWriter, Write},
    path::Path,
    time::Instant,
};

fn fingerprint(frame: &Frame<'_>) -> Vec<u8> {
    frame
        .planes
        .iter()
        .flat_map(|p| {
            p.bytes
                .chunks(p.stride as usize)
                .step_by(13)
                .flat_map(|r| r[..p.width as usize].iter().step_by(17).copied())
        })
        .collect()
}

fn seek_idx(i: u32, n: u32) -> u32 {
    ((i as u64 * 1217 + 173) % u64::from(n.min(3300))) as u32
}

pub fn bench(path: &Path, dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let mut decoder = Decoder::open(path)?;
    let info = decoder.info();
    ensure!(info.frames > 30, "Expected >30 frames");
    let g = Gpu::new(&gpu::instance(), info, None)?;
    let mut out = BufWriter::new(File::create(dir.join("samples.csv"))?);
    writeln!(
        out,
        "mode,frame,pts,decode_ms,upload_render_wait_ms,total_ms"
    )?;
    let mut refs = BTreeMap::new();
    let targets: Vec<_> = (0..105).map(|i| seek_idx(i, info.frames)).collect();
    let mut summary = File::create(dir.join("summary.txt"))?;
    writeln!(summary, "decoder={:?}", crate::decode::Backend::from_env()?)?;
    writeln!(
        summary,
        "{} | Metal | {}x{} | {} frames | {:.4} fps",
        g.adapter.get_info().name,
        info.width,
        info.height,
        info.frames,
        info.fps()
    )?;
    for (name, turn, seek) in [
        ("linear", 0, false),
        ("rotate90", 1, false),
        ("seek", 0, true),
    ] {
        let tex = g.target(turn);
        let view = tex.create_view(&Default::default());
        let mut rows = Vec::new();
        let warm = if seek { 5 } else { 30 };
        let n = if seek { 105 } else { info.frames };
        // Start each sequential pass with its own decoder, outside measured time.
        if !seek {
            decoder = Decoder::open(path)?;
        }
        for i in 0..n {
            let idx = if seek { targets[i as usize] } else { i };
            let start = Instant::now();
            let frame = decoder
                .read(idx)
                .with_context(|| format!("reading {idx}"))?;
            let decoded = start.elapsed().as_secs_f64() * 1000.;
            g.upload.write(&frame);
            g.draw(&view, info.size(turn), turn, true)?;
            let total = start.elapsed().as_secs_f64() * 1000.;
            if seek {
                ensure!(
                    refs.get(&idx) == Some(&fingerprint(&frame)),
                    "Seek pixel mismatch at {idx}"
                );
            } else if name == "linear" && targets.contains(&idx) {
                refs.insert(idx, fingerprint(&frame));
            }
            if i >= warm {
                rows.push((idx, frame.pts, decoded, total - decoded, total));
            }
        }
        let mut times: Vec<_> = rows.iter().map(|r| r.4).collect();
        times.sort_by(f64::total_cmp);
        let len = times.len();
        let budget = 1000. / info.fps();
        let line = format!(
            "{name} n={len} avg={:.4} p50={:.4} p95={:.4} max={:.4} ms over_budget={}",
            times.iter().sum::<f64>() / len as f64,
            times[(len * 50).div_ceil(100) - 1],
            times[(len * 95).div_ceil(100) - 1],
            times[len - 1],
            times.iter().filter(|&&x| x > budget).count()
        );
        println!("{line}");
        writeln!(summary, "{line}")?;
        for (idx, pts, d, g, t) in rows {
            writeln!(out, "{name},{idx},{pts},{d:.6},{g:.6},{t:.6}")?;
        }
        out.flush()?;
    }
    writeln!(
        summary,
        "105/105 seeks matched sampled YUV across all three planes"
    )?;
    Ok(())
}

fn png(path: &Path, [w, h]: [u32; 2], bytes: &[u8]) -> Result<()> {
    let mut encoder = png::Encoder::new(BufWriter::new(File::create(path)?), w, h);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(bytes)?;
    writer.finish()?;
    Ok(())
}

fn verify_color(frame: &Frame<'_>, info: decode::Info, rgba: &[u8]) -> u8 {
    let mut worst = 0;
    let cw = frame.planes[0].width;
    let ch = frame.planes[0].height;
    let [dw, _] = info.size(0);
    let (kr, kg_u, kg_v, kb) = match info.matrix {
        decode::ColorMatrix::Bt709 => (1.5748, 0.187324, 0.468124, 1.8556),
        decode::ColorMatrix::Bt601 => (1.402, 0.344136, 0.714136, 1.772),
    };
    for y in (0..ch).step_by(29) {
        for x in (0..cw).step_by(31) {
            let read = |p: usize, px: u32, py: u32| {
                frame.planes[p].bytes[(py * frame.planes[p].stride + px) as usize] as f64
            };
            let chroma = |p: usize| {
                let sx = x as f64 * 0.5;
                let sy = (y as f64 * 0.5 - 0.25).max(0.);
                let mix = |a: f64, b: f64, t: f64| a * (1. - t) + b * t;
                let row = |j: u32| {
                    let i = sx as u32;
                    mix(
                        read(p, i, j),
                        read(p, (i + 1).min(cw / 2 - 1), j),
                        sx.fract(),
                    )
                };
                mix(
                    row(sy as u32),
                    row((sy as u32 + 1).min(frame.planes[p].height - 1)),
                    sy.fract(),
                ) - 128.
            };
            let (l, u, v) = if info.full_range {
                (read(0, x, y), chroma(1), chroma(2))
            } else {
                (
                    (read(0, x, y) - 16.) * 255. / 219.,
                    chroma(1) * 255. / 224.,
                    chroma(2) * 255. / 224.,
                )
            };
            let expected = [
                (l + kr * v).clamp(0., 255.),
                (l - kg_u * u - kg_v * v).clamp(0., 255.),
                (l + kb * u).clamp(0., 255.),
                255.,
            ];
            let (dx, dy) = match info.rotation {
                1 => (ch - 1 - y, x),
                2 => (cw - 1 - x, ch - 1 - y),
                3 => (y, cw - 1 - x),
                _ => (x, y),
            };
            for (i, c) in expected.iter().enumerate() {
                worst =
                    worst.max(rgba[((dy * dw + dx) * 4) as usize + i].abs_diff(c.round() as u8));
            }
        }
    }
    worst
}

pub fn verify(path: &Path, dir: &Path) -> Result<()> {
    std::fs::create_dir_all(dir)?;
    let mut decoder = Decoder::open(path)?;
    let info = decoder.info();
    let g = Gpu::new(&gpu::instance(), info, None)?;
    let mut worst = 0;
    let mut color = 0;
    for idx in [0, 41, 70, 1985, 2014, info.frames - 1].map(|i| i % info.frames) {
        let frame = decoder.read(idx)?;
        g.upload.write(&frame);
        let mut base = vec![];
        for turn in 0..4 {
            let target = g.target(turn);
            let size = info.size(turn);
            g.draw(&target.create_view(&Default::default()), size, turn, true)?;
            let rgba = g.readback(&target)?;
            if idx == 41 && turn <= 1 {
                png(
                    &dir.join(format!("frame-{idx}-{}.png", turn * 90)),
                    size,
                    &rgba,
                )?;
            }
            if turn == 0 {
                color = color.max(verify_color(&frame, info, &rgba));
                base = rgba;
                continue;
            }
            let (w, h) = (info.width as usize, info.height as usize);
            for (i, pixel) in base.chunks_exact(4).enumerate() {
                let (x, y) = (i % w, i / w);
                let j = match turn {
                    1 => x * h + (h - y - 1),
                    2 => w * h - i - 1,
                    _ => (w - x - 1) * h + y,
                };
                for c in 0..4 {
                    worst = worst.max(pixel[c].abs_diff(rgba[j * 4 + c]));
                }
            }
        }
    }
    println!(
        "6 frames, 4 orientations, max rotation error {worst}/255, sampled BT.709 max error {color}/255"
    );
    ensure!(worst <= 2 && color <= 3, "Pixel verification failed");
    Ok(())
}

pub fn stream(path: &Path, first: u32, count: u32, turn: u32) -> Result<()> {
    let mut d = Decoder::open(path)?;
    let info = d.info();
    ensure!(
        turn < 4 && first < info.frames && count <= info.frames - first,
        "Invalid range or rotation"
    );
    let g = Gpu::new(&gpu::instance(), info, None)?;
    let target = g.target(turn);
    let view = target.create_view(&Default::default());
    let mut out = std::io::stdout().lock();
    for i in first..first + count {
        g.upload.write(&d.read(i)?);
        g.draw(&view, info.size(turn), turn, false)?;
        out.write_all(&g.readback(&target)?)?;
    }
    Ok(())
}

/// Time each request to a completed full-size Metal target. No event loop or
/// idle prefetch here: isolate the proxy and the cost/benefit of cached reads.
pub fn interaction(path: &Path, dir: &Path) -> Result<()> {
    use rust_video_engine::{
        cache::{CachedDecoder, PROXY_BYTES, SOURCE_BYTES},
        proxy,
    };
    std::fs::create_dir_all(dir)?;
    let opened = Instant::now();
    let source = rust_video_engine::exact::open(path)?;
    eprintln!("open_ms={:.3}", opened.elapsed().as_secs_f64() * 1000.);
    let info = source.info();
    ensure!(info.frames >= 60, "Expected at least 60 frames");
    let (sidecar, small) = proxy::probe(path, info)?.context("Run scripts/proxy.sh first")?;
    let g = Gpu::new(&gpu::instance(), info, None)?;
    let pg = g.for_input(small);
    let tex = g.target(0);
    let view = tex.create_view(&Default::default());
    let mut out = BufWriter::new(File::create(dir.join("samples.csv"))?);
    writeln!(
        out,
        "mode,frame,pts,decode_ms,upload_render_wait_ms,total_ms,hit"
    )?;
    let mut measure =
        |mode: &str, dec: &mut CachedDecoder, gpu: &Gpu, idx: u32, record: bool| -> Result<_> {
            let before = dec.hits;
            let start = Instant::now();
            let frame = dec.read(idx)?;
            let decoded = start.elapsed().as_secs_f64() * 1000.;
            gpu.upload.write(&frame);
            gpu.draw(&view, info.size(0), 0, true)?;
            let total = start.elapsed().as_secs_f64() * 1000.;
            let reference = (frame.pts, fingerprint(&frame));
            if record {
                writeln!(
                    out,
                    "{mode},{idx},{},{decoded:.6},{:.6},{total:.6},{}",
                    reference.0,
                    total - decoded,
                    dec.hits - before
                )?;
            }
            Ok(reference)
        };
    let mut full = CachedDecoder::new(source, SOURCE_BYTES);
    let mut preview = CachedDecoder::new(
        Decoder::open_with(&sidecar, decode::Backend::Software)?,
        PROXY_BYTES,
    );
    let mut refs = BTreeMap::new();
    for i in 0..105 {
        let idx = seek_idx(i, info.frames);
        let p = measure("drag", &mut preview, &pg, idx, i >= 5)?;
        let f = measure("release", &mut full, &g, idx, i >= 5)?;
        refs.insert(idx, (p, f));
    }
    drop((preview, full));
    let mut expected = Vec::new();
    for (mode, limit) in [("direct", 0), ("cache", SOURCE_BYTES)] {
        let mut reader = CachedDecoder::new(
            if limit == 0 {
                Decoder::open(path)?
            } else {
                rust_video_engine::exact::open(path)?
            },
            limit,
        );
        let start = 1985.min(info.frames - 31);
        let warm = start - 5..start;
        // Each cycle advances 15 frames, steps back 10 and resumes forward.
        let edit = (0..4).flat_map(|i| {
            let a = start + i * 5;
            (a..a + 15).chain((a + 4..a + 14).rev())
        });
        for (i, idx) in warm.chain(edit).enumerate() {
            let result = measure(mode, &mut reader, &g, idx, i >= 5)?;
            if limit == 0 {
                expected.push(result);
            } else {
                ensure!(result.1 == expected[i].1, "cache mismatch at {idx}");
            }
        }
        ensure!(reader.resident_bytes() <= limit);
    }
    out.flush()?;
    // Outside timed sections, verify each seek against its own linear stream.
    let mut original = Decoder::open(path)?;
    let mut proxy = Decoder::open_with(&sidecar, decode::Backend::Software)?;
    for i in 0..=*refs.last_key_value().unwrap().0 {
        let f = original.read(i)?;
        let p = proxy.read(i)?;
        if let Some((small, big)) = refs.get(&i) {
            ensure!(
                small == &(p.pts, fingerprint(&p)) && big.1 == fingerprint(&f),
                "seek mismatch at {i}"
            );
        }
    }
    println!("Source, proxy and cached reads matched their references");
    Ok(())
}

/// Same VT decoder and renderer, swapping only the surface handoff.
pub fn surfaces(path: &Path, dir: &Path) -> Result<()> {
    use rust_video_engine::surface::NativeRenderer;
    std::fs::create_dir_all(dir)?;
    let open = || Decoder::open_with(path, decode::Backend::VideoToolbox);
    let mut mapped = open()?;
    let mut shared = open()?;
    let info = mapped.info();
    let g = Gpu::new(&gpu::instance(), info, None)?;
    let mut native = NativeRenderer::new(&g)?;
    let tex = g.target(0);
    let view = tex.create_view(&Default::default());
    let mut out = BufWriter::new(File::create(dir.join("surfaces.csv"))?);
    writeln!(out, "mode,frame,total_ms")?;
    let count = info.frames.min(330);
    ensure!(count > 30);
    for i in 0..count {
        // Alternate ordering to distribute first-submission costs.
        for direct in [i % 2 == 0, i % 2 != 0] {
            let start = Instant::now();
            let mode = if direct {
                native.bind(shared.read_surface(i)?)?;
                native.draw(&view, info.size(0), 0)?;
                "native"
            } else {
                g.upload.write(&mapped.read(i)?);
                g.draw(&view, info.size(0), 0, true)?;
                "mapped"
            };
            let ms = start.elapsed().as_secs_f64() * 1000.;
            if i >= 30 {
                writeln!(out, "{mode},{i},{ms:.6}")?;
            }
        }
    }
    out.flush()?;
    // Compare the final RGBA output after seeks, outside timed sections.
    let mut sw = Decoder::open_with(path, decode::Backend::Software)?;
    let mut max_error = 0;
    for i in [0, info.frames / 2, info.frames - 1, 41.min(info.frames - 1)] {
        g.upload.write(&sw.read(i)?);
        native.bind(shared.read_surface(i)?)?;
        for turn in 0..4 {
            let tex = g.target(turn);
            let view = tex.create_view(&Default::default());
            g.draw(&view, info.size(turn), turn, true)?;
            let reference = g.readback(&tex)?;
            native.draw(&view, info.size(turn), turn)?;
            let actual = g.readback(&tex)?;
            max_error = max_error.max(
                reference
                    .iter()
                    .zip(actual)
                    .map(|(a, b)| a.abs_diff(b))
                    .max()
                    .unwrap(),
            );
            ensure!(
                max_error <= 1,
                "Native RGBA mismatch at {i}, rotation {turn}, error {max_error}"
            );
        }
    }
    println!("Native vs software: 4 frames x 4 rotations, maximum RGBA error {max_error}/255");
    Ok(())
}

/// Compare identical editing requests. Separate foreground work from idle
/// lookahead and validate visible pixels against the original after timing.
pub fn regions(path: &Path, dir: &Path, mode: &str) -> Result<()> {
    use rust_video_engine::{
        cache::{CachedDecoder, EDIT_DISK_BYTES, SOURCE_BYTES},
        exact,
    };
    ensure!(decode::Backend::from_env()? == decode::Backend::Software);
    std::fs::create_dir_all(dir)?;
    let opened = Instant::now();
    let source = match mode {
        "prepared" => {
            let (dec, used) = exact::open_source(path)?;
            ensure!(used, "Expected verified all-intra media");
            dec
        }
        "original" | "adaptive" => Decoder::open_interactive(path)?,
        _ => anyhow::bail!("Expected original, adaptive or prepared"),
    };
    let open_ms = opened.elapsed().as_secs_f64() * 1000.;
    let info = source.info();
    ensure!(
        info.frames == 3305 && info.size(0) == [1080, 1920],
        "Expected the reference format"
    );
    let mut reader = CachedDecoder::new(source, SOURCE_BYTES);
    if mode == "adaptive" {
        reader = reader.with_edit_cache(EDIT_DISK_BYTES);
    }
    let gpu = Gpu::new(&gpu::instance(), info, None)?;
    let target = gpu.target(0);
    let view = target.create_view(&Default::default());
    let mut out = BufWriter::new(File::create(dir.join("regions.csv"))?);
    writeln!(
        out,
        "mode,phase,group,pass,frame,total_ms,idle_ms,hit,disk_bytes,ram_bytes"
    )?;
    let mut refs = BTreeMap::new();
    // Warm the codec and pipeline without admitting anything to the edit cache.
    for idx in 0..5 {
        gpu.upload.write(&reader.read(idx)?);
        gpu.draw(&view, info.size(0), 0, true)?;
    }
    let mut measure = |phase: &str, group: u32, pass: u32, idx: u32, idle: bool| -> Result<()> {
        let before = (reader.hits, reader.disk_hits);
        let start = Instant::now();
        let f = reader.read_edit(idx)?;
        gpu.upload.write(&f);
        gpu.draw(&view, info.size(0), 0, true)?;
        let ms = start.elapsed().as_secs_f64() * 1000.;
        let sig = fingerprint(&f);
        if let Some(prev) = refs.insert(idx, sig.clone()) {
            ensure!(prev == sig, "Different pixels on revisit");
        }
        let hit = if reader.disk_hits != before.1 {
            "disk"
        } else if reader.hits != before.0 {
            "ram"
        } else {
            "decode"
        };
        let tick = Instant::now();
        if idle {
            while reader.has_prefetch() {
                reader.prefetch_one()?;
            }
        }
        let idle_ms = tick.elapsed().as_secs_f64() * 1000.;
        let (disk, ram) = (reader.disk_bytes(), reader.resident_bytes());
        ensure!(disk <= EDIT_DISK_BYTES && ram <= SOURCE_BYTES);
        writeln!(
            out,
            "{mode},{phase},{group},{pass},{idx},{ms:.6},{idle_ms:.6},{hit},{disk},{ram}"
        )?;
        Ok(())
    };
    for group in 0..4 {
        for (pass, offset) in [0, 0, 2, 4, 1].into_iter().enumerate() {
            for i in 0..6 {
                let idx = 63 + group * 113 + i * 525 + offset;
                measure(
                    if pass == 0 { "first" } else { "return" },
                    group,
                    pass as u32,
                    idx,
                    true,
                )?;
            }
        }
    }
    // No idle time on a different set of one-off targets.
    for i in 0..100 {
        measure("unique", 4, 0, (i * 1217 + 173) % 3300, false)?;
    }
    out.flush()?;
    let mut sw = Decoder::open_with(path, decode::Backend::Software)?;
    for i in 0..info.frames {
        let f = sw.read(i)?;
        if let Some(expected) = refs.get(&i) {
            ensure!(&fingerprint(&f) == expected, "Source mismatch at {i}");
        }
    }
    println!(
        "mode={mode} open_ms={open_ms:.4} checked=220 disk_hits={} ram_hits={} disk_bytes={}",
        reader.disk_hits,
        reader.hits,
        reader.disk_bytes()
    );
    Ok(())
}
