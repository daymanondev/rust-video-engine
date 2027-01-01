# P5.2 measurements

[Methods and limitations](../p52.md) · [Runs](runs.csv) · [Window intervals](frames.csv) · [Serialized passes](stages.csv) · [Edit cycles](soak.csv)

Window 2000x1640 scale=2. All 51 window runs and 7,301 presentation intervals are included. Before uses the P5.1 playback path with tracing. After uses P5.2.

## Full editor

Before → after. Values are medians of per-run statistics, except skipped pictures, which are summed. Each pair uses the same project. The first presentation interval counts toward every figure below.

| Source | Tracks | Pairs | FPS | Skipped | Prepare p50 ms | Gap p95 ms | Peak RSS MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| ref | 2 | 3 | 29.83 → 29.89 | 2 → 0 | 1.91 → 0.37 | 34.65 → 34.00 | 258.25 → 247.97 |
| ref | 4 | 3 | 29.87 → 29.86 | 0 → 0 | 2.79 → 0.39 | 34.12 → 34.14 | 359.56 → 343.89 |
| ref | 8 | 3 | 29.89 → 29.87 | 0 → 0 | 6.75 → 6.29 | 33.94 → 34.04 | 415.09 → 385.50 |
| hd30 | 2 | 1 | 29.77 → 29.79 | 0 → 0 | 1.41 → 0.29 | 34.13 → 34.26 | 223.08 → 211.80 |
| hd30 | 4 | 1 | 29.76 → 29.74 | 0 → 0 | 2.25 → 0.36 | 34.33 → 33.90 | 281.91 → 263.86 |
| hd30 | 8 | 1 | 29.70 → 29.74 | 0 → 0 | 7.30 → 6.77 | 34.18 → 33.72 | 297.53 → 256.19 |
| hd60 | 2 | 1 | 59.58 → 59.60 | 0 → 0 | 1.51 → 0.20 | 17.58 → 17.43 | 223.19 → 211.11 |
| hd60 | 4 | 1 | 53.48 → 59.44 | 18 → 0 | 2.16 → 0.31 | 18.18 → 17.37 | 288.06 → 267.53 |
| hd60 | 8 | 1 | 59.50 → 59.51 | 0 → 0 | 4.95 → 3.62 | 17.61 → 17.63 | 298.34 → 280.84 |
| uhd30 | 2 | 1 | 29.80 → 29.79 | 0 → 0 | 3.30 → 0.51 | 34.26 → 34.27 | 514.88 → 466.11 |
| uhd30 | 4 | 1 | 29.76 → 29.78 | 0 → 0 | 5.75 → 0.80 | 34.48 → 34.00 | 696.66 → 635.66 |
| uhd30 | 8 | 1 | 29.81 → 29.78 | 0 → 0 | 18.25 → 14.73 | 34.45 → 34.18 | 655.94 → 676.20 |
| uhd60 | 2 | 1 | 59.42 → 59.43 | 0 → 0 | 3.18 → 0.51 | 17.19 → 17.38 | 509.89 → 467.39 |
| uhd60 | 4 | 1 | 59.51 → 59.61 | 0 → 0 | 5.71 → 0.82 | 17.56 → 17.48 | 711.55 → 728.67 |
| uhd60 | 8 | 3 | 55.33 → 56.24 | 36 → 36 | 15.37 → 13.22 | 29.50 → 22.08 | 684.66 → 684.64 |

## Window runs

Video mode omits panel drawing while reserving the same viewport. Later max excludes just the first interval. Long gaps exceed 1.5 frame periods, including startup.

| Source | Tracks | Run | Build | Mode | FPS | First ms | Later max ms | Long gaps | Skipped | CPU s | Peak MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| ref | 2 | 1 | before | ui | 29.45 | 62.84 | 88.38 | 5 | 2 | 2.64 | 271.20 |
| ref | 2 | 1 | after | ui | 29.88 | 59.55 | 34.02 | 1 | 0 | 2.29 | 247.67 |
| ref | 2 | 2 | before | ui | 29.87 | 58.46 | 35.66 | 1 | 0 | 2.60 | 257.94 |
| ref | 2 | 2 | after | ui | 29.89 | 62.21 | 34.98 | 1 | 0 | 2.46 | 248.55 |
| ref | 2 | 3 | before | ui | 29.83 | 65.76 | 35.10 | 1 | 0 | 2.72 | 258.25 |
| ref | 2 | 3 | after | ui | 29.89 | 56.20 | 34.42 | 1 | 0 | 2.30 | 247.97 |
| ref | 4 | 1 | before | ui | 29.88 | 61.57 | 37.07 | 1 | 0 | 4.12 | 360.47 |
| ref | 4 | 1 | after | ui | 29.85 | 66.01 | 34.42 | 1 | 0 | 3.67 | 343.09 |
| ref | 4 | 2 | before | ui | 29.87 | 61.81 | 34.56 | 1 | 0 | 4.22 | 355.22 |
| ref | 4 | 2 | after | ui | 29.86 | 66.58 | 34.70 | 1 | 0 | 3.93 | 344.05 |
| ref | 4 | 3 | before | ui | 29.85 | 60.73 | 34.74 | 1 | 0 | 4.17 | 359.56 |
| ref | 4 | 3 | after | ui | 29.89 | 61.20 | 35.13 | 1 | 0 | 3.76 | 343.89 |
| ref | 8 | 1 | before | ui | 29.89 | 57.50 | 34.35 | 1 | 0 | 6.68 | 415.09 |
| ref | 8 | 1 | after | ui | 29.88 | 59.39 | 34.23 | 1 | 0 | 6.65 | 385.09 |
| ref | 8 | 1 | after | video | 29.86 | 62.01 | 34.09 | 1 | 0 | 6.59 | 384.53 |
| ref | 8 | 2 | before | ui | 29.89 | 60.15 | 34.74 | 1 | 0 | 6.46 | 403.00 |
| ref | 8 | 2 | after | ui | 29.86 | 61.01 | 34.85 | 1 | 0 | 6.01 | 385.50 |
| ref | 8 | 2 | after | video | 29.89 | 55.11 | 34.82 | 1 | 0 | 6.09 | 384.33 |
| ref | 8 | 3 | before | ui | 29.85 | 66.27 | 34.55 | 1 | 0 | 6.57 | 427.20 |
| ref | 8 | 3 | after | ui | 29.87 | 90.28 | 34.41 | 1 | 0 | 6.52 | 398.72 |
| ref | 8 | 3 | after | video | 29.87 | 56.95 | 34.09 | 1 | 0 | 6.29 | 403.19 |
| hd30 | 2 | 1 | before | ui | 29.77 | 60.18 | 34.39 | 1 | 0 | 1.46 | 223.08 |
| hd30 | 2 | 1 | after | ui | 29.79 | 61.93 | 34.43 | 1 | 0 | 1.41 | 211.80 |
| hd30 | 4 | 1 | before | ui | 29.76 | 74.87 | 35.36 | 1 | 0 | 2.42 | 281.91 |
| hd30 | 4 | 1 | after | ui | 29.74 | 64.40 | 34.60 | 1 | 0 | 2.32 | 263.86 |
| hd30 | 8 | 1 | before | ui | 29.70 | 67.27 | 34.31 | 1 | 0 | 4.04 | 297.53 |
| hd30 | 8 | 1 | after | ui | 29.74 | 64.95 | 33.89 | 1 | 0 | 3.65 | 256.19 |
| hd30 | 8 | 1 | after | video | 29.73 | 62.90 | 34.60 | 1 | 0 | 3.93 | 256.14 |
| hd60 | 2 | 1 | before | ui | 59.58 | 49.13 | 18.11 | 1 | 0 | 1.97 | 223.19 |
| hd60 | 2 | 1 | after | ui | 59.60 | 49.94 | 17.70 | 1 | 0 | 1.35 | 211.11 |
| hd60 | 4 | 1 | before | ui | 53.48 | 48.29 | 160.89 | 5 | 18 | 2.99 | 288.06 |
| hd60 | 4 | 1 | after | ui | 59.44 | 58.10 | 17.58 | 1 | 0 | 2.88 | 267.53 |
| hd60 | 8 | 1 | before | ui | 59.50 | 49.39 | 27.22 | 2 | 0 | 4.67 | 298.34 |
| hd60 | 8 | 1 | after | ui | 59.51 | 48.36 | 17.91 | 1 | 0 | 4.62 | 280.84 |
| uhd30 | 2 | 1 | before | ui | 29.80 | 57.01 | 34.35 | 1 | 0 | 3.03 | 514.88 |
| uhd30 | 2 | 1 | after | ui | 29.79 | 57.32 | 36.76 | 1 | 0 | 2.77 | 466.11 |
| uhd30 | 4 | 1 | before | ui | 29.76 | 66.61 | 34.65 | 1 | 0 | 5.43 | 696.66 |
| uhd30 | 4 | 1 | after | ui | 29.78 | 60.75 | 34.32 | 1 | 0 | 5.12 | 635.66 |
| uhd30 | 8 | 1 | before | ui | 29.81 | 104.87 | 60.48 | 2 | 0 | 9.48 | 655.94 |
| uhd30 | 8 | 1 | after | ui | 29.78 | 68.26 | 38.83 | 1 | 0 | 8.73 | 676.20 |
| uhd60 | 2 | 1 | before | ui | 59.42 | 57.60 | 20.77 | 1 | 0 | 3.97 | 509.89 |
| uhd60 | 2 | 1 | after | ui | 59.43 | 46.59 | 17.64 | 1 | 0 | 3.41 | 467.39 |
| uhd60 | 4 | 1 | before | ui | 59.51 | 53.71 | 17.92 | 1 | 0 | 7.11 | 711.55 |
| uhd60 | 4 | 1 | after | ui | 59.61 | 66.26 | 37.13 | 2 | 0 | 6.34 | 728.67 |
| uhd60 | 8 | 1 | before | ui | 53.57 | 79.48 | 88.54 | 11 | 18 | 12.83 | 677.23 |
| uhd60 | 8 | 1 | after | ui | 43.58 | 81.85 | 670.79 | 6 | 26 | 16.63 | 758.88 |
| uhd60 | 8 | 1 | after | video | 55.37 | 61.30 | 84.99 | 8 | 13 | 11.84 | 764.39 |
| uhd60 | 8 | 2 | before | ui | 55.33 | 77.65 | 53.95 | 14 | 12 | 12.85 | 684.66 |
| uhd60 | 8 | 2 | after | ui | 56.24 | 75.01 | 90.51 | 9 | 10 | 11.93 | 684.64 |
| uhd60 | 8 | 3 | before | ui | 57.45 | 68.15 | 52.05 | 12 | 6 | 12.71 | 686.77 |
| uhd60 | 8 | 3 | after | ui | 59.64 | 70.62 | 29.58 | 4 | 0 | 11.86 | 667.70 |

## Serialized phases

Medians in milliseconds over frames 10–99. Decode and upload are per-frame worker maxima. Ready combines prepare and flush before taking the median. Each render pass waits for completion.

| Source | Tracks | Build | Decode | Upload | Prepare | Flush | Video | Panel | Ready |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| ref | 2 | before | 0.02 | 0.76 | 0.80 | 1.28 | 1.30 | 1.36 | 2.08 |
| ref | 2 | after | 0.02 | 0.09 | 0.15 | 1.26 | 1.29 | 1.36 | 1.41 |
| ref | 4 | before | 0.03 | 1.55 | 1.59 | 2.57 | 1.33 | 1.38 | 4.12 |
| ref | 4 | after | 0.02 | 0.16 | 0.24 | 1.26 | 1.29 | 1.35 | 1.50 |
| ref | 8 | before | 4.01 | 2.02 | 4.82 | 2.61 | 1.34 | 1.39 | 7.67 |
| ref | 8 | after | 3.87 | 0.07 | 4.01 | 2.55 | 1.33 | 1.39 | 6.71 |
| hd30 | 8 | before | 3.94 | 1.67 | 5.10 | 2.60 | 1.34 | 1.37 | 7.86 |
| hd30 | 8 | after | 3.94 | 0.05 | 4.10 | 2.55 | 1.35 | 1.40 | 6.65 |
| uhd60 | 8 | before | 10.35 | 8.46 | 15.45 | 5.14 | 1.34 | 1.39 | 20.45 |
| uhd60 | 8 | after | 9.56 | 0.33 | 9.85 | 3.81 | 1.34 | 1.38 | 13.54 |

## Repeated edits

One eight-file HD30 session. The exit scan reported 0 leaks and 0 leaked bytes. macOS restricted process inspection. A short scan cannot rule out longer-term growth.

| Cycles | Median RSS MiB | Max RSS MiB | Max YUV MiB | Max scratch MiB | Skipped |
| --- | ---: | ---: | ---: | ---: | ---: |
| 1–10 | 303.91 | 321.83 | 23.73 | 142.38 | 0 |
| 11–20 | 325.23 | 334.08 | 23.73 | 166.11 | 4 |
| 21–30 | 320.42 | 324.50 | 23.73 | 166.11 | 4 |
| 31–40 | 329.02 | 331.95 | 23.73 | 189.84 | 6 |
