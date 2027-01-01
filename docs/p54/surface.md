# P5.4 measurements · Surface copy diagnostic

[Method and limitations](../p54.md) · [UHD60 runs](surface_runs.csv) · [Intervals](surface_frames.csv)

Before is P5.4 and after is the experimental build without surface copy flags. All runs use eight tracks. RSS and macOS footprint are separate process peaks in MiB. CPU time is in seconds.

## UHD60

All 1,837 presentation intervals are included. The p95 and maximum gap are in milliseconds.

| Pair | Build | FPS | Skipped | Gap p95 | Max gap | RSS | Footprint | CPU |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | before | 59.80 | 0 | 18.51 | 67.67 | 677.56 | 952.91 | 23.72 |
| 1 | after | 59.49 | 2 | 18.33 | 69.93 | 669.08 | 946.20 | 23.57 |
| 2 | before | 48.18 | 61 | 39.26 | 216.61 | 671.39 | 948.52 | 23.89 |
| 2 | after | 15.96 | 264 | 355.80 | 743.17 | 718.94 | 1006.72 | 22.41 |
| 3 | before | 59.46 | 2 | 18.47 | 99.59 | 672.61 | 950.03 | 23.67 |
| 3 | after | 59.07 | 4 | 21.28 | 83.20 | 673.22 | 950.44 | 24.17 |
