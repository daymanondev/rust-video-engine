//! Magnetic snapping targets and overlap checks for trim and move drags.
use rust_video_engine::timeline::Project;

pub(super) const THRESHOLD_PX: f32 = 8.0;

pub(super) fn targets(
    project: &Project,
    playhead: u32,
    exclude: Option<(usize, usize)>,
) -> Vec<u32> {
    let mut out = Vec::with_capacity(
        project.tracks.iter().map(Vec::len).sum::<usize>() * 2 + project.captions.len() * 2 + 3,
    );
    out.push(0);
    out.push(playhead);
    out.push(project.info().frames);
    for (lane, track) in project.tracks.iter().enumerate() {
        for (index, clip) in track.iter().enumerate() {
            if exclude == Some((lane, index)) {
                continue;
            }
            out.push(clip.at);
            out.push(clip.end());
        }
    }
    for cap in &project.captions {
        out.push(cap.at);
        out.push(cap.end());
    }
    out.sort_unstable();
    out.dedup();
    out
}

pub(super) fn snap_edge(
    raw_frame: f64,
    min: u32,
    max: u32,
    targets: &[u32],
    px_per_frame: f64,
) -> (u32, Option<u32>) {
    let unsnapped = raw_frame.round().clamp(f64::from(min), f64::from(max)) as u32;
    let radius = f64::from(THRESHOLD_PX) / px_per_frame.max(1e-6);
    let mut best: Option<(u32, f64)> = None;
    for &t in targets {
        if t < min || t > max {
            continue;
        }
        let dist = (f64::from(t) - raw_frame).abs();
        if dist <= radius && best.is_none_or(|(_, d)| dist < d) {
            best = Some((t, dist));
        }
    }
    match best {
        Some((t, _)) => (t, Some(t)),
        None => (unsnapped, None),
    }
}

pub(super) fn snap_clip(
    raw_at: f64,
    length: u32,
    targets: &[u32],
    px_per_frame: f64,
) -> (u32, Option<u32>) {
    let unsnapped = raw_at.round().max(0.0) as u32;
    let radius = f64::from(THRESHOLD_PX) / px_per_frame.max(1e-6);
    let raw_end = raw_at + f64::from(length);
    let mut best: Option<(u32, u32, f64)> = None;
    for &t in targets {
        let lead_dist = (f64::from(t) - raw_at).abs();
        if lead_dist <= radius && best.is_none_or(|(_, _, d)| lead_dist < d) {
            best = Some((t, t, lead_dist));
        }
        if let Some(at) = t.checked_sub(length) {
            let trail_dist = (f64::from(t) - raw_end).abs();
            if trail_dist <= radius && best.is_none_or(|(_, _, d)| trail_dist < d) {
                best = Some((at, t, trail_dist));
            }
        }
    }
    match best {
        Some((at, guide, _)) => (at, Some(guide)),
        None => (unsnapped, None),
    }
}

pub(super) fn move_valid(
    project: &Project,
    from_lane: usize,
    clip_index: usize,
    dest_lane: usize,
    at: u32,
    length: u32,
) -> bool {
    let Some(end) = at.checked_add(length) else {
        return false;
    };
    let Some(track) = project.tracks.get(dest_lane) else {
        return false;
    };
    track.iter().enumerate().all(|(i, other)| {
        if dest_lane == from_lane && i == clip_index {
            return true;
        }
        end <= other.at || at >= other.end()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> Project {
        serde_json::from_str(
            r#"{
            "version":1,"size":[640,360],"rate":[30,1],
            "tracks":[
                [{"path":"a.mp4","at":0,"source":0,"length":30,
                  "gain":1.0,"opacity":1.0,"rect":[0,0,1,1],"audio_only":false},
                 {"path":"a.mp4","at":60,"source":0,"length":30,
                  "gain":1.0,"opacity":1.0,"rect":[0,0,1,1],"audio_only":false}],
                [{"path":"b.mp4","at":45,"source":0,"length":25,
                  "gain":1.0,"opacity":1.0,"rect":[0,0,1,1],"audio_only":false}]
            ]
        }"#,
        )
        .unwrap()
    }

    #[test]
    fn targets_include_playhead_boundaries_and_other_tracks() {
        let p = fixture();
        let list = targets(&p, 20, Some((0, 0)));
        assert_eq!(list, vec![0, 20, 45, 60, 70, 90]);
    }

    #[test]
    fn snap_edge_respects_threshold_clamps_and_zoom() {
        let list = vec![0, 45, 60];
        // At 1 px/frame, radius is 8 frames.
        assert_eq!(snap_edge(41.0, 1, 90, &list, 1.0), (45, Some(45)));
        assert_eq!(snap_edge(36.0, 1, 90, &list, 1.0), (36, None));
        // Respect min/max bounds.
        assert_eq!(snap_edge(41.0, 1, 44, &list, 1.0), (41, None));
        // At 4 px/frame, radius shrinks to 2 frames.
        assert_eq!(snap_edge(42.0, 1, 90, &list, 4.0), (42, None));
        assert_eq!(snap_edge(43.5, 1, 90, &list, 4.0), (45, Some(45)));
    }

    #[test]
    fn snap_clip_snaps_leading_and_trailing_edges_without_underflow() {
        let list = vec![0, 45, 70, 90];
        // Leading edge near 45.
        assert_eq!(snap_clip(43.0, 20, &list, 2.0), (45, Some(45)));
        // Trailing edge near 70 (raw end = 68 -> at = 50).
        assert_eq!(snap_clip(48.0, 20, &list, 2.0), (50, Some(70)));
        // Target 0 is shorter than clip length so only leading edge applies.
        assert_eq!(snap_clip(1.0, 20, &list, 2.0), (0, Some(0)));
        // Outside threshold leaves rounded position unchanged.
        assert_eq!(snap_clip(15.4, 20, &list, 2.0), (15, None));
    }

    #[test]
    fn move_valid_checks_same_and_other_tracks() {
        let p = fixture();
        // Moving clip (0, 0) into gap [30, 60) is valid.
        assert!(move_valid(&p, 0, 0, 0, 30, 30));
        // Moving clip (0, 0) onto its own old range is valid.
        assert!(move_valid(&p, 0, 0, 0, 10, 30));
        // Overlapping clip (0, 1) at [60, 90) is invalid.
        assert!(!move_valid(&p, 0, 0, 0, 40, 30));
        // On track 1, [45, 70) blocks [30, 60) but allows [0, 30) and [70, 100).
        assert!(!move_valid(&p, 0, 0, 1, 30, 30));
        assert!(move_valid(&p, 0, 0, 1, 0, 30));
        assert!(move_valid(&p, 0, 0, 1, 70, 30));
        assert!(!move_valid(&p, 0, 0, 1, u32::MAX, 10));
    }
}
