# P5.5 measurements · transfer synchronization

[Method and limitations](../../p55.md) · [Process data](runs.csv) · [All intervals](frames.csv) · [Summary](summary.csv)

Before is P5.4 and after is P5.5. Times are milliseconds, RSS is the peak in MiB and CPU is user plus system seconds. Packed and direct are percentages of lane uploads. Long gaps exceed 25 ms after the first interval.

## Eight-track CPU playback

The summary uses medians across processes and totals for skips and long gaps.

| Source | Build | FPS | Skips | Gap p95 | Prep p95 | Long gaps | Direct % | Packed % | RSS | CPU |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| derived | before | 59.89 | 0 | 18.23 | 11.10 | 3 | 3.01 | 0.00 | 667.23 | 42.28 |
| derived | after | 59.90 | 0 | 17.83 | 10.15 | 0 | 0.00 | 0.00 | 579.27 | 42.08 |
| eclipse | before | 59.73 | 4 | 18.45 | 5.16 | 2 | 0.83 | 0.00 | 1240.16 | 14.81 |
| eclipse | after | 59.77 | 0 | 17.94 | 4.38 | 0 | 0.00 | 0.00 | 1049.59 | 15.05 |
| loop | before | 59.96 | 0 | 17.04 | 10.76 | 2 | 2.34 | 0.00 | 697.36 | 114.29 |
| loop | after | 59.96 | 0 | 17.30 | 10.64 | 5 | 0.00 | 0.00 | 576.48 | 113.74 |
| continuous | before | 59.53 | 13 | 18.72 | 4.57 | 2 | 0.38 | 0.00 | 1241.84 | 71.17 |
| continuous | after | 59.96 | 0 | 17.40 | 4.37 | 0 | 0.00 | 0.00 | 1048.38 | 70.19 |

![Maximum gaps by timeline second](gaps.svg)

Each bar covers 60 source indices, grouped by the index that ended the gap. An overshoot goes into the last bin. Empty bins have no presentation.

### Individual processes

| Pair | Source | Build | FPS | Skips | Gap p95 | Prep p95 | Long gaps | Direct % | Packed % | RSS | CPU |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | derived | before | 59.89 | 0 | 18.23 | 11.13 | 1 | 3.08 | 0.00 | 667.69 | 42.28 |
| 1 | derived | after | 59.86 | 0 | 17.37 | 10.01 | 0 | 0.00 | 0.00 | 579.83 | 42.08 |
| 2 | derived | before | 59.89 | 0 | 16.87 | 11.10 | 0 | 2.86 | 0.00 | 667.23 | 42.39 |
| 2 | derived | after | 59.90 | 0 | 18.58 | 10.16 | 0 | 0.00 | 0.00 | 579.12 | 42.07 |
| 3 | derived | before | 59.87 | 0 | 18.68 | 10.98 | 2 | 3.01 | 0.00 | 666.91 | 42.16 |
| 3 | derived | after | 59.91 | 0 | 17.83 | 10.15 | 0 | 0.00 | 0.00 | 579.27 | 42.23 |
| 1 | eclipse | before | 59.17 | 4 | 17.13 | 5.87 | 2 | 1.89 | 0.00 | 1240.16 | 14.81 |
| 1 | eclipse | after | 59.77 | 0 | 18.14 | 4.38 | 0 | 0.00 | 0.00 | 1047.17 | 15.05 |
| 2 | eclipse | before | 59.75 | 0 | 18.57 | 4.63 | 0 | 0.55 | 0.00 | 1240.19 | 14.88 |
| 2 | eclipse | after | 59.73 | 0 | 17.94 | 4.40 | 0 | 0.00 | 0.00 | 1049.59 | 15.12 |
| 3 | eclipse | before | 59.73 | 0 | 18.45 | 5.16 | 0 | 0.83 | 0.00 | 1146.39 | 14.78 |
| 3 | eclipse | after | 59.77 | 0 | 17.34 | 4.35 | 0 | 0.00 | 0.00 | 1049.67 | 14.59 |
| 1 | loop | before | 59.96 | 0 | 17.04 | 10.76 | 2 | 2.34 | 0.00 | 697.36 | 114.29 |
| 1 | loop | after | 59.96 | 0 | 17.30 | 10.64 | 5 | 0.00 | 0.00 | 576.48 | 113.74 |
| 1 | continuous | before | 59.53 | 13 | 18.72 | 4.57 | 2 | 0.38 | 0.00 | 1241.84 | 71.17 |
| 1 | continuous | after | 59.96 | 0 | 17.40 | 4.37 | 0 | 0.00 | 0.00 | 1048.38 | 70.19 |

## Immediate replay on eight HD tracks

[Visits](resume.csv) · [Processes](resume_runs.csv) · [Summary](resume_summary.csv)

Skips and restored frames cover repeat visits. First Play and repeat Play measure time to the next picture.

| Build | First seek | First Play | Repeat Play | Seek to motion | 15th | Restored | Skips | RSS |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| before | 231.06 | 53.85 | 54.31 | 55.67 | 521.81 | 168 | 0 | 488.30 |
| after | 230.09 | 54.68 | 58.60 | 59.88 | 525.89 | 168 | 0 | 489.89 |

## Eight-track mapped VideoToolbox playback

One trace per source through frame 360. The native path below is a separate test.

| Source | Build | FPS | Skips | Gap p95 | Prep p95 | Long gaps | Direct % | Packed % | RSS | CPU |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| derived | after | 1.31 | 428 | 2429.06 | 2427.65 | 11 | 0.00 | 0.00 | 664.86 | 2.40 |
| eclipse | after | 1.86 | 390 | 890.09 | 889.50 | 13 | 0.00 | 0.00 | 1321.53 | 1.79 |

## Single-stream VideoToolbox handoff

[All paired samples](handoff_frames.csv) · [Summary](handoff.csv)

| Source | Mode | Median | p95 | Max RGBA error out of 255 |
| --- | ---: | ---: | ---: | ---: |
| derived | mapped | 12.76 | 17.20 | 0 |
| derived | native | 7.79 | 10.74 | 0 |
| eclipse | mapped | 11.91 | 15.48 | 0 |
| eclipse | native | 7.40 | 9.57 | 0 |
