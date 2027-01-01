# P5.3 recovery measurements

[Study and limitations](../p53.md) · [All intervals](recovery_frames.csv) · [Runs](recovery_runs.csv) · [Controlled jumps](catch_up.csv)

Before uses P5.2 with measurement hooks. After includes the indexed forward recovery change. These ten runs are independent of the [initial series](measurements.md).

## UHD60

All 3,521 presentation intervals are included. Long gaps exceed 25 ms after the initial interval. Direct is the percentage of lane uploads using direct texture writes. Both p95 columns use milliseconds.

| Pair | Build | FPS | Skipped | Gap p95 | Prepare p95 | Max gap ms | Long gaps | Direct % | Peak MiB | CPU s |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | before | 59.74 | 0 | 20.79 | 20.02 | 62.43 | 6 | 41.27 | 759.44 | 23.68 |
| 1 | after | 59.46 | 2 | 17.47 | 15.39 | 67.95 | 6 | 7.17 | 675.89 | 23.80 |
| 2 | before | 59.69 | 0 | 20.71 | 19.79 | 72.46 | 7 | 39.34 | 675.14 | 23.67 |
| 2 | after | 59.83 | 0 | 17.66 | 9.70 | 63.87 | 0 | 2.35 | 671.38 | 23.61 |
| 3 | before | 59.68 | 0 | 22.33 | 21.58 | 64.89 | 9 | 42.94 | 728.98 | 24.10 |
| 3 | after | 59.80 | 0 | 17.36 | 11.01 | 66.49 | 1 | 3.19 | 672.22 | 23.51 |
| 4 | before | 59.40 | 2 | 21.63 | 20.89 | 69.82 | 8 | 42.90 | 667.36 | 23.97 |
| 4 | after | 59.78 | 0 | 17.33 | 12.06 | 74.34 | 0 | 3.84 | 684.03 | 23.87 |
| 5 | before | 47.30 | 75 | 23.70 | 22.48 | 789.48 | 10 | 43.01 | 702.64 | 25.21 |
| 5 | after | 59.73 | 0 | 17.32 | 12.41 | 60.31 | 2 | 4.74 | 670.12 | 23.77 |

## Controlled jump

Both paths use the final binary. Lookahead 0 uses ordinary preparation and 1 uses the live playback path. Each pair checks the complete output for identical pixels.

| Pair | Lookahead | From | To | Prepare ms | Complete ms |
| --- | ---: | ---: | ---: | ---: | ---: |
| 1 | 0 | 59 | 96 | 825.06 | 836.52 |
| 1 | 1 | 59 | 96 | 304.82 | 313.71 |
| 2 | 1 | 59 | 96 | 296.91 | 308.24 |
| 2 | 0 | 59 | 96 | 736.79 | 746.87 |
| 3 | 0 | 59 | 96 | 728.35 | 743.35 |
| 3 | 1 | 59 | 96 | 306.16 | 320.13 |
