# P5.4 measurements · NASA eclipse control

[Method and limitations](../p54.md) · [UHD60 runs](eclipse_runs.csv) · [Intervals](eclipse_frames.csv)

Before is P5.3 and after is P5.4. All runs use eight tracks. RSS and macOS footprint are separate process peaks in MiB. CPU time is in seconds.

## UHD60

All 2,085 presentation intervals are included. The p95 and maximum gap are in milliseconds.

| Pair | Build | FPS | Skipped | Gap p95 | Max gap | RSS | Footprint | CPU |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | before | 47.38 | 75 | 17.98 | 539.47 | 1261.56 | 1592.86 | 13.83 |
| 1 | after | 59.82 | 0 | 17.45 | 66.69 | 1145.12 | 1426.85 | 13.89 |
| 2 | before | 59.76 | 0 | 17.52 | 67.21 | 1240.69 | 1522.17 | 14.17 |
| 2 | after | 59.81 | 0 | 17.43 | 55.71 | 1144.80 | 1426.39 | 14.60 |
| 3 | before | 59.78 | 0 | 17.66 | 64.28 | 1149.09 | 1430.75 | 14.09 |
| 3 | after | 59.81 | 0 | 17.27 | 69.11 | 1241.77 | 1523.83 | 15.09 |
