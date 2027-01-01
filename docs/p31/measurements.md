# P3.1 benchmark measurements

All times are milliseconds except preparation. Each aggregate is the median of three per-run values. Percentiles use the nearest rank. CSVs contain group labels, indices and measurements.

## One-time preparation

| Mode | Bytes | Seconds |
| --- | ---: | ---: |
| GOP 8 | 1288430701 | 13.03 |
| All-intra | 1735043743 | 15.89 |

## Interaction latency

| Mode | Drag p95 | Release p50 | Release p95 | Release >50 / 100 | Local steps p95 | Hits / 100 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| P3 original | 8.05 | 81.11 | 171.47 | 71 | 2.03 | 70 |
| P3.1 original | 9.88 | 84.45 | 186.55 | 73 | 3.73 | 70 |
| P3.1 GOP 8 | 18.18 | 18.48 | 50.80 | 7 | 5.38 | 70 |
| P3.1 all-intra | 10.71 | 11.07 | 16.52 | 0 | 2.87 | 70 |

## Windowed playback

| Mode | Present calls/s | Gap p95 | Gaps >50 / 450 | Peak RSS MiB |
| --- | ---: | ---: | ---: | ---: |
| P3 original | 29.965 | 37.51 | 3 | 275.53 |
| P3.1 original | 29.988 | 35.32 | 0 | 222.80 |
| P3.1 GOP 8 | 29.987 | 35.36 | 0 | 206.77 |
| P3.1 all-intra | 29.996 | 35.38 | 0 | 208.33 |

## Individual runs

| Mode | Run | Drag p95 | Release p50 | Release p95 | Release >50 / 100 | Local steps p95 | Peak RSS MiB |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| P3 original | 1 | 8.56 | 81.13 | 170.11 | 72 | 1.88 | 276.22 |
| P3 original | 2 | 7.95 | 80.26 | 171.47 | 71 | 2.05 | 264.53 |
| P3 original | 3 | 8.05 | 81.11 | 171.78 | 70 | 2.03 | 275.53 |
| P3.1 original | 1 | 8.38 | 84.45 | 186.55 | 72 | 2.01 | 225.81 |
| P3.1 original | 2 | 9.88 | 82.31 | 180.82 | 73 | 3.73 | 219.31 |
| P3.1 original | 3 | 18.62 | 122.24 | 298.56 | 84 | 5.48 | 222.80 |
| P3.1 GOP 8 | 1 | 18.18 | 18.48 | 50.80 | 7 | 5.38 | 213.09 |
| P3.1 GOP 8 | 2 | 34.24 | 26.12 | 105.93 | 22 | 5.52 | 206.58 |
| P3.1 GOP 8 | 3 | 8.23 | 14.48 | 26.66 | 0 | 4.33 | 206.77 |
| P3.1 all-intra | 1 | 10.71 | 11.49 | 17.53 | 0 | 2.87 | 203.44 |
| P3.1 all-intra | 2 | 8.29 | 10.91 | 16.52 | 0 | 5.40 | 208.45 |
| P3.1 all-intra | 3 | 10.78 | 11.07 | 15.53 | 0 | 2.06 | 208.33 |

Median all-intra open time including integrity checks was 3297.96 ms. Preparation and opening are excluded from frame timings.

## VideoToolbox with two Metal input paths

| Input | Mapped p50 | Mapped p95 | Native p50 | Native p95 |
| --- | ---: | ---: | ---: | ---: |
| H.264 | 4.25 | 7.32 | 3.41 | 5.70 |
| HEVC 4K | 9.68 | 13.80 | 6.51 | 9.42 |

[Interaction data](interactions.csv) · [Paired Metal timings](surfaces.csv)

CSV groups before, plain, after and final correspond to P3 original, P3.1 original, P3.1 GOP 8 and P3.1 all-intra. Each interaction row combines a far seek and an independent local step at the same ordinal position.
