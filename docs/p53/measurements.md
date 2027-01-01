# P5.3 measurements

[Study and limitations](../p53.md) · [Visits](resume.csv) · [Resume runs](resume_runs.csv) · [UHD60 intervals](frames.csv) · [UHD60 runs](uhd_runs.csv) · [Edit cycles](cycles.csv) · [Edit runs](edit_runs.csv)

Before uses the P5.2 playback path with measurement hooks. After uses P5.3. All runs use eight tracks, full controls and the same audio clock.

## Play after a seek

Each row is a separate process. First measures Play to motion on the initial visit. Seek, motion, combined and 15th are medians of four later visits. Combined includes the actual dwell. Skips cover all four repeats. Times are milliseconds. Process peaks include first use and shutdown.

| Source | Dwell | Pair | Build | First | Seek | Motion | Combined | 15th | Skips | Peak MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| ref | 0 | 1 | before | 54.52 | 1.12 | 239.52 | 240.59 | 659.74 | 16 | 487.67 |
| ref | 0 | 1 | after | 46.09 | 1.21 | 58.32 | 59.64 | 525.09 | 0 | 711.59 |
| ref | 0 | 2 | before | 53.20 | 1.23 | 240.34 | 241.61 | 652.19 | 16 | 510.62 |
| ref | 0 | 2 | after | 55.86 | 1.25 | 56.79 | 58.04 | 523.06 | 0 | 701.09 |
| ref | 0 | 3 | before | 51.70 | 1.16 | 241.48 | 242.64 | 652.57 | 16 | 486.45 |
| ref | 0 | 3 | after | 53.70 | 1.68 | 57.91 | 59.57 | 524.66 | 0 | 706.45 |
| ref | 250 | 1 | before | 49.63 | 1.27 | 254.24 | 506.11 | 669.02 | 18 | 482.41 |
| ref | 250 | 1 | after | 53.94 | 1.28 | 54.06 | 306.49 | 520.71 | 0 | 720.78 |
| ref | 250 | 2 | before | 52.44 | 1.33 | 248.43 | 500.85 | 671.75 | 19 | 496.34 |
| ref | 250 | 2 | after | 56.39 | 1.27 | 49.63 | 301.69 | 516.23 | 0 | 700.64 |
| ref | 250 | 3 | before | 46.02 | 1.32 | 261.28 | 513.62 | 682.01 | 20 | 485.08 |
| ref | 250 | 3 | after | 51.89 | 1.48 | 51.95 | 304.37 | 518.58 | 0 | 718.86 |
| hd30 | 0 | 1 | before | 48.94 | 1.11 | 172.09 | 173.24 | 592.57 | 8 | 343.33 |
| hd30 | 0 | 1 | after | 49.07 | 1.28 | 57.11 | 58.36 | 523.91 | 0 | 446.48 |
| hd30 | 0 | 2 | before | 55.92 | 1.12 | 176.40 | 177.54 | 591.05 | 10 | 346.95 |
| hd30 | 0 | 2 | after | 54.62 | 1.10 | 55.89 | 56.93 | 522.28 | 0 | 429.50 |
| hd30 | 0 | 3 | before | 47.75 | 1.26 | 185.06 | 186.28 | 595.19 | 9 | 351.20 |
| hd30 | 0 | 3 | after | 51.21 | 1.16 | 62.90 | 64.06 | 529.65 | 0 | 435.02 |
| hd30 | 250 | 1 | before | 54.28 | 1.33 | 217.44 | 469.74 | 633.64 | 14 | 355.81 |
| hd30 | 250 | 1 | after | 140.31 | 1.35 | 54.56 | 307.05 | 521.15 | 0 | 440.09 |
| hd30 | 250 | 2 | before | 48.92 | 1.18 | 186.00 | 438.18 | 605.00 | 10 | 362.22 |
| hd30 | 250 | 2 | after | 49.61 | 1.50 | 53.14 | 305.97 | 523.74 | 12 | 467.50 |
| hd30 | 250 | 3 | before | 49.10 | 1.63 | 275.64 | 528.13 | 735.38 | 27 | 348.81 |
| hd30 | 250 | 3 | after | 52.00 | 1.30 | 52.25 | 303.77 | 518.99 | 0 | 433.67 |

## UHD60

All 2,656 presentation intervals are included. Long gaps exceed 25 ms after the initial interval. Direct is the percentage of lane uploads using direct texture writes. Both p95 columns use milliseconds.

| Pair | Build | FPS | Skipped | Gap p95 | Prepare p95 | Max gap ms | Long gaps | Direct % | Peak MiB | CPU s |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | before | 56.37 | 18 | 27.39 | 24.71 | 86.16 | 17 | 44.77 | 672.83 | 24.11 |
| 1 | after | 13.27 | 280 | 507.60 | 507.20 | 777.94 | 11 | 4.01 | 657.84 | 33.76 |
| 2 | before | 41.47 | 110 | 30.95 | 29.38 | 797.30 | 15 | 44.62 | 672.77 | 25.38 |
| 2 | after | 59.16 | 4 | 18.92 | 17.85 | 59.92 | 9 | 9.31 | 681.77 | 23.83 |
| 3 | before | 2.55 | 396 | 942.82 | 934.18 | 942.82 | 18 | 45.00 | 725.73 | 45.34 |
| 3 | after | 57.80 | 12 | 17.48 | 11.40 | 161.71 | 4 | 3.80 | 668.47 | 23.82 |
| 4 | before | 32.98 | 166 | 30.26 | 30.04 | 1754.27 | 13 | 46.02 | 768.06 | 21.36 |
| 4 | after | 57.81 | 8 | 21.84 | 21.22 | 81.87 | 11 | 11.05 | 699.42 | 24.05 |
| 5 | before | 53.90 | 35 | 29.65 | 28.36 | 123.65 | 25 | 43.87 | 766.14 | 23.94 |
| 5 | after | 59.48 | 2 | 17.75 | 15.95 | 80.47 | 7 | 6.93 | 741.25 | 23.83 |

## Twelve edit cycles

One process per build with alternating start positions. The CSV records sampled RSS separately from the process peak.

| Build | Skipped | Peak MiB | CPU s |
| --- | ---: | ---: | ---: |
| before | 2 | 357.62 | 43.07 |
| after | 0 | 427.08 | 48.46 |
