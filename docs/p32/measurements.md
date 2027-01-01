# P3.2 measurements

Times are in milliseconds. Each run contains 24 first visits, 96 returns and 100 scattered requests. Hits count only returns. Extra bytes measure the maximum logical scratch file length or the prepared video file, excluding the shared proxy, filesystem overhead and the source. Idle work is timed separately from the frame request.

## Median of three runs

| Mode | Open | First p95 | Return p50 | Return p95 | Scattered p95 | First idle p95 | RAM hits | File hits | Extra bytes |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| original | 7.13 | 163.18 | 80.43 | 172.77 | 174.04 | 7.15 | 0 | 0 | 0 |
| adaptive | 8.74 | 166.81 | 2.16 | 4.83 | 176.41 | 8.07 | 12 | 84 | 133747200 |
| prepared | 3282.10 | 22.98 | 17.40 | 24.45 | 15.20 | 12.84 | 0 | 0 | 1735043743 |

## Per-run results

| Mode | Run | Open | First p95 | Return p50 | Return p95 | Scattered p95 | First idle p95 | RAM hits | File hits | Extra bytes |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| original | 1 | 23.09 | 172.63 | 80.61 | 185.05 | 174.04 | 6.03 | 0 | 0 | 0 |
| original | 2 | 7.13 | 162.17 | 80.43 | 168.18 | 171.96 | 7.15 | 0 | 0 | 0 |
| original | 3 | 6.82 | 163.18 | 79.64 | 172.77 | 183.89 | 7.42 | 0 | 0 | 0 |
| adaptive | 1 | 8.74 | 169.19 | 2.16 | 4.83 | 170.03 | 8.07 | 12 | 84 | 133747200 |
| adaptive | 2 | 7.09 | 162.08 | 2.16 | 3.65 | 182.92 | 7.26 | 12 | 84 | 133747200 |
| adaptive | 3 | 8.82 | 166.81 | 2.21 | 5.70 | 176.41 | 10.74 | 12 | 84 | 133747200 |
| prepared | 1 | 3327.79 | 22.97 | 18.11 | 24.45 | 15.20 | 12.84 | 0 | 0 | 1735043743 |
| prepared | 2 | 3274.97 | 22.98 | 17.16 | 25.05 | 15.31 | 12.65 | 0 | 0 | 1735043743 |
| prepared | 3 | 3282.10 | 23.59 | 17.40 | 24.41 | 14.92 | 13.34 | 0 | 0 | 1735043743 |

[All request timings](requests.csv)
