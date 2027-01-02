# P5.7 quick8 measurements

[Method and interpretation](../p57.md) · [Processes](runs.csv) · [Intervals](frames.csv) · [Paired changes](changes.csv)

Before is P5.6 and after is P5.7. Pairs 1 and 3 started with P5.6. Pair 2 started with P5.7. Every process used four native and four software lanes.

CPU uses 100% per core. RSS and footprint are process peaks in MiB. All times are milliseconds. Long gaps exceed 25 ms after the first interval. Max also excludes the first interval. The cut column uses the first index at or past 720. Percentiles and FPS include startup of playback.

| Pair | Build | Hz | CPU % | RSS | Footprint | FPS | Skips | Long | First | Max | Gap p99 | Prepare p95 | Cut |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | before | 24000 | 191.68 | 414.25 | 638.66 | 59.85 | 0 | 2 | 82.92 | 33.18 | 18.20 | 5.95 | 18.20 |
| 1 | after | 24000 | 182.48 | 388.97 | 615.99 | 59.88 | 0 | 1 | 47.03 | 56.13 | 17.68 | 6.63 | 16.70 |
| 2 | before | 24000 | 193.79 | 409.50 | 631.49 | 59.85 | 0 | 2 | 71.27 | 36.81 | 17.68 | 3.29 | 20.13 |
| 2 | after | 24000 | 185.56 | 402.55 | 626.72 | 59.85 | 0 | 1 | 56.21 | 53.62 | 17.44 | 6.19 | 16.69 |
| 3 | before | 24000 | 193.24 | 430.23 | 662.10 | 59.13 | 11 | 6 | 78.45 | 100.80 | 17.78 | 4.36 | 100.80 |
| 3 | after | 24000 | 184.81 | 412.67 | 636.36 | 59.87 | 0 | 0 | 59.90 | 20.86 | 17.64 | 4.28 | 16.74 |

## Median of three process measurements per build

| Build | Hz | CPU % | RSS | Footprint | FPS | Skips | Long | First | Max | Gap p99 | Prepare p95 | Cut |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| before | 24000 | 193.24 | 414.25 | 638.66 | 59.85 | 0 | 2 | 78.45 | 36.81 | 17.78 | 4.36 | 20.13 |
| after | 24000 | 184.81 | 402.55 | 626.72 | 59.87 | 0 | 1 | 56.21 | 53.62 | 17.64 | 6.19 | 16.70 |

## Start and synchronized cut

Each row shows preparation time for the first interval and the cut, then the largest gap among indices 718 through 722. The window includes the frames immediately before and after the cut to catch a displaced stall.

| Pair | Build | First prepare | Index | Cut prepare | Cut gap | Window max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | before | 29.53 | 720 | 17.97 | 18.20 | 18.20 |
| 1 | after | 5.49 | 720 | 5.39 | 16.70 | 17.64 |
| 2 | before | 16.02 | 720 | 19.84 | 20.13 | 20.13 |
| 2 | after | 4.84 | 720 | 4.98 | 16.69 | 16.79 |
| 3 | before | 16.15 | 720 | 99.54 | 100.80 | 100.80 |
| 3 | after | 3.32 | 720 | 3.83 | 16.74 | 17.26 |
