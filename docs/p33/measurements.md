# P3.3 local performance measurements

All latency and gap columns are milliseconds. CPU is process user plus system time in seconds. RSS is the peak resident set in MiB. Each summary cell uses the median of the per-run results except the worst presentation gap and the total number of long intervals.

## Seeks across three runs

| Version | Threads | First p50 | First p95 | Return p50 | Return p95 | Scattered p50 | Scattered p95 | CPU | RSS |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| p32 | 4 | 76.22 | 165.06 | 2.07 | 6.59 | 77.63 | 171.74 | 37.68 | 203.30 |
| p33 | 12 | 33.74 | 75.37 | 2.11 | 4.58 | 36.03 | 77.46 | 43.54 | 260.75 |

## Seeks by run

| Version | Run | Threads | First p50 | First p95 | Return p50 | Return p95 | Scattered p50 | Scattered p95 | CPU | RSS |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| p32 | 1 | 4 | 74.20 | 165.67 | 2.16 | 6.59 | 77.63 | 171.74 | 37.68 | 201.11 |
| p32 | 2 | 4 | 78.83 | 165.06 | 2.05 | 6.75 | 77.02 | 166.39 | 37.42 | 216.38 |
| p32 | 3 | 4 | 76.22 | 162.59 | 2.07 | 3.49 | 81.81 | 175.70 | 38.23 | 203.30 |
| p33 | 1 | 12 | 33.61 | 76.25 | 2.09 | 4.58 | 38.85 | 80.44 | 43.54 | 269.67 |
| p33 | 2 | 12 | 36.50 | 75.37 | 2.12 | 6.66 | 35.67 | 72.06 | 43.85 | 260.75 |
| p33 | 3 | 12 | 33.74 | 72.44 | 2.11 | 3.33 | 36.03 | 77.46 | 43.52 | 255.16 |

## Window playback across six runs

| Version | Calls/s | Gap p95 | Worst gap | Gaps >50 / 900 | CPU | RSS |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| p32 | 29.987 | 35.992 | 45.099 | 0 | 1.620 | 220.523 |
| p33 | 30.004 | 34.477 | 57.704 | 1 | 1.690 | 267.391 |

## Window playback by run

| Version | Run | Calls/s | Gap p95 | Worst gap | Gaps >50 / 150 | CPU | RSS |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| p32 | 1 | 29.982 | 35.668 | 39.073 | 0 | 1.650 | 216.484 |
| p32 | 2 | 30.009 | 35.327 | 35.776 | 0 | 1.560 | 224.656 |
| p32 | 3 | 29.998 | 35.866 | 45.099 | 0 | 1.590 | 222.859 |
| p32 | 4 | 29.974 | 36.117 | 37.951 | 0 | 1.580 | 216.984 |
| p32 | 5 | 29.993 | 37.078 | 42.406 | 0 | 1.750 | 218.734 |
| p32 | 6 | 29.974 | 36.188 | 40.782 | 0 | 1.820 | 222.312 |
| p33 | 1 | 30.002 | 34.189 | 36.199 | 0 | 1.590 | 263.906 |
| p33 | 2 | 30.001 | 34.317 | 35.985 | 0 | 1.790 | 269.734 |
| p33 | 3 | 30.003 | 34.504 | 35.106 | 0 | 1.690 | 265.047 |
| p33 | 4 | 30.004 | 34.450 | 37.046 | 0 | 1.600 | 271.484 |
| p33 | 5 | 30.004 | 34.530 | 36.307 | 0 | 1.780 | 275.172 |
| p33 | 6 | 30.011 | 34.575 | 57.704 | 1 | 1.690 | 262.469 |

## Continuous playback with P3.3

| Early frame | Calls/s | Gap p95 | Gap p99 | Worst gap | Gaps >50 / 900 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 0 | 29.921 | 35.885 | 38.802 | 67.648 | 3 |
| 1 | 30.000 | 34.545 | 35.473 | 36.858 | 0 |

[Continuous playback timings](pacing.csv)

[All seek requests](requests.csv) · [Window measurements](windows.csv)
