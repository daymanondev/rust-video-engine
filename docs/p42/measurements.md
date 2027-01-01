# P4.2 local measurements

See [method and caveats](../p42.md), [paired launches](playback.csv), [audio processes](audio.csv), [seek processes](seeks.csv) and [all 2,160 offsets](sync.csv).

## Six paired processes per workload

Change compares medians relative to P4.1. The last column counts pairs where P4.2 was lower. FPS targets 30. CPU sums user and system time. RSS is the process peak. Cache builds run without a window or device. Each probe process builds the complete cache five times. The extract and mix processes each export one project-length WAV.

| Metric | P4.1 | P4.2 | Change | Lower in pairs |
|---|---:|---:|---:|---:|
| Player CPU (s) | 2.005 | 1.850 | -7.73% | 6 |
| Player peak RSS (MiB) | 273.836 | 276.594 | +1.01% | 3 |
| First picture (ms) | 257.536 | 259.048 | +0.59% | 3 |
| First audio estimate (ms) | 275.594 | 274.827 | -0.28% | 3 |
| Audio worker (ms) | 184.917 | 145.909 | -21.10% | 6 |
| Preview scratch (MiB) | 40.344 | 27.361 | -32.18% | 6 |
| FPS | 29.907 | 29.907 | +0.00% | 3 |
| Frame interval p95 (ms) | 34.579 | 34.724 | +0.42% | 2 |
| Five cache builds CPU (s) | 0.840 | 0.705 | -16.07% | 6 |
| Five cache builds wall (s) | 0.885 | 0.735 | -16.95% | 6 |
| Five cache builds peak RSS (MiB) | 27.508 | 28.031 | +1.90% | 1 |
| Extract CPU (s) | 0.170 | 0.165 | -2.94% | 2 |
| Extract wall (s) | 0.180 | 0.160 | -11.11% | 4 |
| Extract peak RSS (MiB) | 62.062 | 22.727 | -63.38% | 6 |
| Mix CPU (s) | 0.190 | 0.190 | +0.00% | 2 |
| Mix wall (s) | 0.200 | 0.170 | -15.00% | 6 |
| Mix peak RSS (MiB) | 67.766 | 24.695 | -63.56% | 6 |

## Player launches in measurement order

| Round | Version | CPU s | Peak MiB | First picture ms | Worker ms | FPS | Gap p95 ms | Underruns |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| 1 | P4.1 | 1.980 | 280.828 | 273.107 | 193.630 | 29.906 | 34.622 | 0 |
| 1 | P4.2 | 1.840 | 279.125 | 252.607 | 145.536 | 29.923 | 34.696 | 0 |
| 2 | P4.2 | 1.740 | 269.000 | 265.489 | 146.281 | 29.867 | 34.400 | 0 |
| 2 | P4.1 | 1.890 | 277.344 | 259.562 | 230.084 | 29.866 | 34.400 | 0 |
| 3 | P4.1 | 2.030 | 280.188 | 255.511 | 181.267 | 29.867 | 34.521 | 0 |
| 3 | P4.2 | 1.840 | 278.719 | 270.255 | 152.774 | 29.909 | 34.686 | 0 |
| 4 | P4.2 | 1.860 | 285.812 | 230.104 | 151.413 | 29.912 | 34.991 | 0 |
| 4 | P4.1 | 2.040 | 270.328 | 253.632 | 181.837 | 29.923 | 35.188 | 0 |
| 5 | P4.1 | 2.060 | 269.891 | 235.203 | 187.998 | 29.910 | 35.459 | 0 |
| 5 | P4.2 | 1.920 | 272.781 | 265.651 | 144.260 | 29.872 | 34.752 | 0 |
| 6 | P4.2 | 1.910 | 274.469 | 229.432 | 142.135 | 29.905 | 35.196 | 0 |
| 6 | P4.1 | 1.980 | 268.938 | 261.379 | 171.663 | 29.908 | 34.537 | 0 |

## Playback through seeks

Each row represents one fresh process and 360 offset measurements. The two stall rows include an intentional 72 ms delay after frame 112. Time columns are in milliseconds. Waits count callback buffers pending the initial sample after starting or seeking. Underruns count later callback buffers that could not read PCM.

| Version | Mode | Seek p50 | Offset p95 | Max offset | Over 1 frame | Skipped | Waits | Underruns |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| P4.1 | source | 45.007 | 2.615 | 3.966 | 0 | 0 | 0 | 0 |
| P4.2 | source | 45.989 | 2.446 | 5.197 | 0 | 0 | 0 | 0 |
| P4.2 | mix | 47.642 | 2.087 | 2.727 | 0 | 0 | 0 | 0 |
| P4.1 | mix | 44.179 | 2.578 | 3.695 | 0 | 0 | 0 | 0 |
| P4.1 | stall | 78.229 | 3.037 | 17.373 | 0 | 1 | 0 | 0 |
| P4.2 | stall | 63.881 | 2.035 | 46.077 | 1 | 0 | 0 | 0 |
