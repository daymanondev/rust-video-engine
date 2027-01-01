# P5.4 measurements · Replay and memory

[Method and limitations](../p54.md) · [UHD60 runs](uhd_runs.csv) · [Intervals](uhd_frames.csv)

Before is P5.3 and after is P5.4. All runs use eight tracks. RSS and macOS footprint are separate process peaks in MiB. CPU time is in seconds.

## Replay

[All visits](resume.csv) · [Processes](resume_runs.csv) · [Median results](summary.csv)

Dwell, first Play, repeated Play and the 15th presentation are in milliseconds. Play measures time until the next picture. Restored counts exact cached composites. Skips cover the four repeated visits per process.

| Source | Dwell | Build | First Play | Repeat Play | 15th | Restored | Skipped | RSS | Footprint | CPU |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| ref | 0 | before | 49.53 | 57.28 | 523.82 | 0 | 0 | 706.75 | 912.75 | 16.09 |
| ref | 0 | after | 52.95 | 57.13 | 523.89 | 168 | 0 | 474.41 | 717.61 | 14.83 |
| ref | 250 | before | 49.08 | 51.48 | 518.36 | 0 | 0 | 721.50 | 927.31 | 16.63 |
| ref | 250 | after | 51.18 | 48.23 | 515.13 | 168 | 0 | 479.20 | 734.60 | 15.16 |
| hd30 | 0 | before | 46.40 | 57.80 | 524.97 | 0 | 0 | 432.67 | 638.61 | 16.09 |
| hd30 | 0 | after | 53.86 | 57.51 | 524.44 | 168 | 0 | 347.53 | 590.78 | 8.97 |
| hd30 | 250 | before | 53.37 | 52.83 | 519.45 | 0 | 0 | 433.41 | 639.27 | 16.50 |
| hd30 | 250 | after | 49.56 | 54.64 | 521.55 | 168 | 0 | 355.98 | 605.60 | 9.22 |

### Individual processes

| Pair | Source | Dwell | Build | First Play | Repeat Play | 15th | Restored | Skipped | RSS | Footprint | CPU |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | ref | 0 | before | 49.68 | 57.28 | 523.82 | 0 | 0 | 706.75 | 912.75 | 16.04 |
| 1 | ref | 0 | after | 52.95 | 57.13 | 523.89 | 56 | 0 | 474.41 | 717.61 | 14.42 |
| 2 | ref | 0 | before | 45.62 | 55.62 | 522.09 | 0 | 0 | 699.28 | 905.30 | 16.12 |
| 2 | ref | 0 | after | 61.40 | 58.59 | 525.75 | 56 | 0 | 490.23 | 741.75 | 15.04 |
| 3 | ref | 0 | before | 49.53 | 57.57 | 524.07 | 0 | 0 | 714.05 | 920.11 | 16.09 |
| 3 | ref | 0 | after | 48.94 | 56.04 | 523.08 | 56 | 0 | 472.33 | 715.52 | 14.83 |
| 1 | ref | 250 | before | 53.52 | 48.70 | 515.02 | 0 | 0 | 721.50 | 927.31 | 16.29 |
| 1 | ref | 250 | after | 55.88 | 51.18 | 517.31 | 56 | 0 | 471.22 | 734.60 | 15.36 |
| 2 | ref | 250 | before | 47.34 | 51.48 | 518.86 | 0 | 0 | 685.59 | 898.14 | 16.72 |
| 2 | ref | 250 | after | 51.18 | 47.55 | 514.66 | 56 | 0 | 479.20 | 722.42 | 14.51 |
| 3 | ref | 250 | before | 49.08 | 51.86 | 518.36 | 0 | 0 | 733.73 | 939.67 | 16.63 |
| 3 | ref | 250 | after | 50.23 | 48.23 | 515.13 | 56 | 0 | 491.53 | 734.78 | 15.16 |
| 1 | hd30 | 0 | before | 46.40 | 59.47 | 525.59 | 0 | 0 | 432.67 | 638.61 | 15.92 |
| 1 | hd30 | 0 | after | 54.00 | 57.51 | 524.44 | 56 | 0 | 347.53 | 590.78 | 9.07 |
| 2 | hd30 | 0 | before | 46.01 | 56.75 | 522.67 | 0 | 0 | 429.11 | 635.08 | 16.09 |
| 2 | hd30 | 0 | after | 50.62 | 58.41 | 525.09 | 56 | 0 | 354.98 | 598.30 | 8.97 |
| 3 | hd30 | 0 | before | 93.33 | 57.80 | 524.97 | 0 | 0 | 434.22 | 642.06 | 16.47 |
| 3 | hd30 | 0 | after | 53.86 | 57.42 | 524.42 | 56 | 0 | 342.81 | 586.03 | 8.77 |
| 1 | hd30 | 250 | before | 46.05 | 48.26 | 515.08 | 0 | 0 | 441.61 | 643.03 | 16.84 |
| 1 | hd30 | 250 | after | 50.41 | 48.56 | 515.41 | 56 | 0 | 355.98 | 607.08 | 9.55 |
| 2 | hd30 | 250 | before | 53.58 | 54.04 | 521.27 | 0 | 0 | 431.11 | 637.03 | 16.50 |
| 2 | hd30 | 250 | after | 48.69 | 55.64 | 521.55 | 56 | 0 | 362.58 | 605.60 | 9.16 |
| 3 | hd30 | 250 | before | 53.37 | 52.83 | 519.45 | 0 | 0 | 433.41 | 639.27 | 16.31 |
| 3 | hd30 | 250 | after | 49.56 | 54.64 | 521.60 | 56 | 0 | 351.75 | 594.97 | 9.22 |

## Twelve editing cycles

[Cycles](cycles.csv) · [Process data](edit_runs.csv)

| Build | Restored | Skipped | RSS | Footprint | CPU |
| --- | ---: | ---: | ---: | ---: | ---: |
| before | 0 | 17 | 438.52 | 632.28 | 47.03 |
| after | 14 | 0 | 351.33 | 565.95 | 39.41 |

## UHD60

All 1,966 presentation intervals are included. The p95 and maximum gap are in milliseconds.

| Pair | Build | FPS | Skipped | Gap p95 | Max gap | RSS | Footprint | CPU |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | before | 59.47 | 2 | 17.65 | 80.30 | 714.66 | 991.70 | 23.76 |
| 1 | after | 26.54 | 194 | 169.10 | 320.75 | 675.50 | 952.69 | 22.22 |
| 2 | before | 59.75 | 0 | 17.26 | 72.20 | 678.42 | 955.17 | 23.74 |
| 2 | after | 59.80 | 0 | 17.91 | 67.68 | 684.50 | 961.06 | 23.66 |
| 3 | before | 59.80 | 0 | 17.41 | 63.04 | 669.80 | 946.97 | 23.62 |
| 3 | after | 59.75 | 0 | 17.57 | 77.83 | 707.48 | 984.69 | 23.79 |
