# P5.4 measurements · Derived UHD60 follow-up

[Method and limitations](../p54.md) · [UHD60 runs](control_runs.csv) · [Intervals](control_frames.csv)

Before is P5.3 and after is P5.4. All runs use eight tracks. RSS and macOS footprint are separate process peaks in MiB. CPU time is in seconds.

## UHD60

All 2,003 presentation intervals are included. The p95 and maximum gap are in milliseconds.

| Pair | Build | FPS | Skipped | Gap p95 | Max gap | RSS | Footprint | CPU |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | before | 58.93 | 5 | 21.36 | 67.19 | 716.41 | 993.66 | 23.42 |
| 1 | after | 59.77 | 0 | 17.52 | 59.88 | 661.98 | 939.33 | 23.66 |
| 2 | before | 54.67 | 29 | 28.53 | 88.05 | 687.61 | 964.83 | 25.25 |
| 2 | after | 50.78 | 54 | 42.53 | 125.01 | 757.80 | 1035.24 | 25.50 |
| 3 | before | 56.96 | 17 | 26.41 | 78.25 | 744.31 | 1025.86 | 25.57 |
| 3 | after | 50.50 | 54 | 41.80 | 146.99 | 694.19 | 971.63 | 25.93 |
