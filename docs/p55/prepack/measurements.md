# P5.5 measurements · initial prepacking

[Method and limitations](../../p55.md) · [Process data](runs.csv) · [All intervals](frames.csv) · [Summary](summary.csv)

Before is P5.4 and after is P5.5. Times are milliseconds, RSS is the peak in MiB and CPU is user plus system seconds. Packed and direct are percentages of lane uploads. Long gaps exceed 25 ms after the first interval.

## Eight-track CPU playback

The summary uses medians across processes and totals for skips and long gaps.

| Source | Build | FPS | Skips | Gap p95 | Prep p95 | Long gaps | Direct % | Packed % | RSS | CPU |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| derived | before | 59.87 | 4 | 17.28 | 10.48 | 11 | 2.55 | 0.00 | 682.19 | 42.38 |
| derived | after | 58.42 | 33 | 18.03 | 11.57 | 18 | 3.69 | 46.16 | 684.97 | 40.87 |
| eclipse | before | 59.79 | 0 | 17.31 | 4.35 | 0 | 0.55 | 0.00 | 1241.94 | 14.99 |
| eclipse | after | 59.74 | 42 | 17.78 | 4.44 | 3 | 0.83 | 5.78 | 1240.09 | 14.44 |
| loop | before | 59.56 | 12 | 17.31 | 10.93 | 12 | 2.63 | 0.00 | 690.62 | 114.23 |
| loop | after | 59.83 | 4 | 17.93 | 10.76 | 9 | 3.09 | 44.65 | 773.91 | 109.57 |
| continuous | before | 59.95 | 0 | 17.77 | 4.51 | 0 | 0.11 | 0.00 | 1142.75 | 70.72 |
| continuous | after | 59.96 | 0 | 18.45 | 4.57 | 1 | 0.27 | 4.55 | 1241.52 | 68.42 |

![Maximum gaps by timeline second](gaps.svg)

Each bar covers 60 source indices, grouped by the index that ended the gap. An overshoot goes into the last bin. Empty bins have no presentation.

### Individual processes

| Pair | Source | Build | FPS | Skips | Gap p95 | Prep p95 | Long gaps | Direct % | Packed % | RSS | CPU |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | derived | before | 59.89 | 0 | 18.42 | 12.40 | 3 | 3.95 | 0.00 | 676.42 | 42.50 |
| 1 | derived | after | 58.35 | 17 | 18.48 | 11.37 | 9 | 3.69 | 45.24 | 686.31 | 40.87 |
| 2 | derived | before | 59.50 | 4 | 17.02 | 10.48 | 5 | 2.55 | 0.00 | 702.64 | 42.38 |
| 2 | derived | after | 58.42 | 16 | 17.35 | 11.73 | 7 | 3.95 | 46.43 | 675.73 | 40.87 |
| 3 | derived | before | 59.87 | 0 | 17.28 | 10.38 | 3 | 1.97 | 0.00 | 682.19 | 42.37 |
| 3 | derived | after | 59.88 | 0 | 18.03 | 11.57 | 2 | 3.52 | 46.16 | 684.97 | 41.02 |
| 1 | eclipse | before | 59.83 | 0 | 17.08 | 4.70 | 0 | 1.11 | 0.00 | 1242.12 | 14.99 |
| 1 | eclipse | after | 59.82 | 0 | 18.12 | 4.44 | 0 | 0.83 | 5.64 | 1240.97 | 14.52 |
| 2 | eclipse | before | 59.79 | 0 | 17.64 | 4.06 | 0 | 0.55 | 0.00 | 1241.94 | 15.01 |
| 2 | eclipse | after | 52.80 | 42 | 16.93 | 5.12 | 3 | 1.57 | 7.25 | 1215.97 | 14.44 |
| 3 | eclipse | before | 59.76 | 0 | 17.31 | 4.35 | 0 | 0.55 | 0.00 | 1238.48 | 14.98 |
| 3 | eclipse | after | 59.74 | 0 | 17.78 | 4.35 | 0 | 0.55 | 5.78 | 1240.09 | 14.26 |
| 1 | loop | before | 59.56 | 12 | 17.31 | 10.93 | 12 | 2.63 | 0.00 | 690.62 | 114.23 |
| 1 | loop | after | 59.83 | 4 | 17.93 | 10.76 | 9 | 3.09 | 44.65 | 773.91 | 109.57 |
| 1 | continuous | before | 59.95 | 0 | 17.77 | 4.51 | 0 | 0.11 | 0.00 | 1142.75 | 70.72 |
| 1 | continuous | after | 59.96 | 0 | 18.45 | 4.57 | 1 | 0.27 | 4.55 | 1241.52 | 68.42 |

## Immediate replay on eight HD tracks

[Visits](resume.csv) · [Processes](resume_runs.csv) · [Summary](resume_summary.csv)

Skips and restored frames cover repeat visits. First Play and repeat Play measure time to the next picture.

| Build | First seek | First Play | Repeat Play | Seek to motion | 15th | Restored | Skips | RSS |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| before | 260.12 | 50.53 | 56.41 | 57.63 | 523.19 | 168 | 0 | 474.48 |
| after | 227.60 | 54.84 | 54.79 | 55.83 | 522.45 | 168 | 0 | 481.88 |

## Eight-track mapped VideoToolbox playback

One trace per source through frame 360. The native path below is a separate test.

| Source | Build | FPS | Skips | Gap p95 | Prep p95 | Long gaps | Direct % | Packed % | RSS | CPU |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| derived | after | 1.50 | 430 | 1986.06 | 1985.41 | 13 | 0.00 | 0.00 | 683.61 | 2.31 |
| eclipse | after | 1.89 | 386 | 850.97 | 850.20 | 13 | 0.00 | 0.00 | 1284.61 | 1.86 |

## Single-stream VideoToolbox handoff

[All paired samples](handoff_frames.csv) · [Summary](handoff.csv)

| Source | Mode | Median | p95 | Max RGBA error out of 255 |
| --- | ---: | ---: | ---: | ---: |
| derived | mapped | 12.21 | 16.46 | 0 |
| derived | native | 7.72 | 10.08 | 0 |
| eclipse | mapped | 11.83 | 15.16 | 0 |
| eclipse | native | 7.27 | 9.60 | 0 |
