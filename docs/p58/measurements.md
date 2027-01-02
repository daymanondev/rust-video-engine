# P5.8 quick8 measurements

[Method and limitations](../p58.md) · [Processes](runs.csv) · [Intervals](frames.csv) · [Paired changes](changes.csv)

Before is P5.7 and after is P5.8. Pair 2 starts with P5.8. The other pairs start with P5.7. Each process uses four VideoToolbox and four software layers. All times are milliseconds. CPU uses 100% per core. Peak RSS is in MiB.

## Outside the cut

Steady intervals exclude the first presentation interval and any interval spanning timeline indices 718–722. Long means over 25 ms. The last two columns identify the slowest steady interval and time spent preparing that picture.

| Pair | Build | Count | Long | Over 50 | Skips | Gap p99 | Max | Prepare p95 | Prepare p99 | Index | Prepare |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | before | 202 | 48 | 41 | 684 | 676.28 | 734.68 | 454.20 | 675.24 | 556 | 730.28 |
| 1 | after | 894 | 0 | 0 | 0 | 17.70 | 23.71 | 4.27 | 9.46 | 2 | 9.46 |
| 2 | before | 888 | 11 | 1 | 6 | 30.07 | 50.45 | 11.45 | 29.74 | 119 | 50.08 |
| 2 | after | 856 | 9 | 6 | 38 | 25.32 | 206.88 | 6.97 | 17.15 | 84 | 204.34 |
| 3 | before | 468 | 78 | 75 | 426 | 153.46 | 164.53 | 126.54 | 152.21 | 705 | 164.25 |
| 3 | after | 873 | 7 | 4 | 21 | 22.07 | 145.96 | 6.73 | 17.95 | 847 | 145.03 |

## Complete runs

FPS and skips include startup and the cut. Cut is the interval ending at or immediately after index 720. Window max covers indices 718–722.

| Pair | Build | Hz | CPU % | RSS | Footprint | FPS | Skips | First | Cut | Window max |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | before | 24000 | 152.50 | 385.05 | 616.77 | 13.57 | 696 | 291.53 | 91.50 | 91.50 |
| 1 | after | 24000 | 180.56 | 396.89 | 621.28 | 59.86 | 0 | 56.57 | 17.12 | 17.12 |
| 2 | before | 24000 | 185.74 | 392.16 | 616.55 | 59.45 | 6 | 55.81 | 16.64 | 16.72 |
| 2 | after | 24000 | 186.85 | 368.14 | 623.11 | 57.33 | 38 | 64.82 | 16.87 | 17.10 |
| 3 | before | 24000 | 172.70 | 378.92 | 603.08 | 30.78 | 435 | 58.73 | 110.79 | 110.79 |
| 3 | after | 24000 | 185.81 | 383.72 | 610.85 | 58.46 | 21 | 52.24 | 15.78 | 17.39 |

## Medians across three processes

| Build | CPU % | RSS | Footprint | FPS | Gap p99 | Max | Prepare p95 | Prepare p99 | Cut |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| before | 172.70 | 385.05 | 616.55 | 30.78 | 153.46 | 164.53 | 126.54 | 152.21 | 91.50 |
| after | 185.81 | 383.72 | 621.28 | 58.46 | 22.07 | 145.96 | 6.73 | 17.15 | 16.87 |
