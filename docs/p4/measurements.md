# P4 local measurements

See the [method and limitations](../p4.md) and [individual submissions](sync.csv). Each median row takes the median of three run values per column. CPU includes user and system time. RSS is peak process resident memory. All gap, drift, start and seek columns use milliseconds.

## Playback with two rotations and one paused seek

| Run | FPS | Gap p95 | Max gap | Over 50 ms | Wall s | CPU s | RSS MiB | Decode ms | Peaks ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| p33-1 | 30.022 | 34.411 | 43.032 | 0.000 | 5.430 | 1.230 | 274.234 | – | – |
| p4-1 | 29.884 | 34.711 | 51.119 | 1.000 | 5.780 | 1.800 | 317.297 | 143.180 | 23.163 |
| p33-2 | 30.004 | 35.034 | 45.273 | 0.000 | 5.430 | 1.770 | 271.812 | – | – |
| p4-2 | 29.889 | 34.912 | 50.723 | 1.000 | 5.520 | 1.710 | 321.422 | 139.855 | 22.775 |
| p33-3 | 25.219 | 54.761 | 590.722 | 9.000 | 6.240 | 1.580 | 260.594 | – | – |
| p4-3 | 29.915 | 34.357 | 46.100 | 0.000 | 5.560 | 1.690 | 307.750 | 142.106 | 23.134 |
| p33 median | 30.004 | 35.034 | 45.273 | 0.000 | 5.430 | 1.580 | 271.812 | – | – |
| p4 median | 29.889 | 34.711 | 50.723 | 1.000 | 5.560 | 1.710 | 317.297 | 142.106 | 23.134 |

## Absolute A/V drift with three playing seeks

| Run | p50 | p95 | Max | Over 1 frame | Skipped | Start p50 | Seek p50 | Max seek | Wall s | CPU s | RSS MiB | Decode ms | Peaks ms |
|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| source-1 | 1.424 | 2.490 | 58.067 | 3 | 0 | 18.435 | 46.827 | 135.234 | 12.770 | 4.060 | 329.125 | 140.067 | 22.147 |
| mix-1 | 1.493 | 2.357 | 3.004 | 0 | 0 | 17.697 | 63.575 | 66.339 | 12.730 | 4.170 | 332.781 | 162.872 | 22.852 |
| source-2 | 1.651 | 3.195 | 4.757 | 0 | 0 | 16.038 | 38.870 | 66.520 | 12.650 | 4.180 | 315.250 | 136.763 | 20.432 |
| mix-2 | 2.380 | 3.415 | 4.998 | 0 | 0 | 18.842 | 46.255 | 62.202 | 12.720 | 4.230 | 331.297 | 162.938 | 22.844 |
| source-3 | 2.030 | 2.977 | 4.010 | 0 | 0 | 18.528 | 39.399 | 66.283 | 12.840 | 3.470 | 323.484 | 139.688 | 23.258 |
| mix-3 | 1.342 | 3.188 | 4.297 | 0 | 0 | 14.578 | 46.484 | 66.392 | 12.700 | 4.160 | 321.250 | 164.143 | 26.006 |
| mix median | 1.493 | 3.188 | 4.297 | 0 | 0 | 17.697 | 46.484 | 66.339 | 12.720 | 4.170 | 331.297 | 162.938 | 22.852 |
| source median | 1.651 | 2.977 | 4.757 | 0 | 0 | 18.435 | 39.399 | 66.520 | 12.770 | 4.060 | 323.484 | 139.688 | 22.147 |

## WAV extraction and mixed export

| Run | Wall s | CPU s | RSS MiB |
|---|---:|---:|---:|
| extract-1 | 0.200 | 0.180 | 63.875 |
| export-1 | 0.200 | 0.200 | 74.375 |
| extract-2 | 0.220 | 0.180 | 67.328 |
| export-2 | 0.250 | 0.210 | 68.281 |
| extract-3 | 0.210 | 0.190 | 66.812 |
| export-3 | 0.210 | 0.200 | 74.438 |
| export median | 0.210 | 0.200 | 74.375 |
| extract median | 0.210 | 0.180 | 66.812 |

Compared all 10,576,000 channel samples per file. Maximum error in PCM16 units was 1 for extraction and 1 for the mix. The 575,999-frame background changed 1,150,680 channel samples by more than one unit relative to 60% source gain alone during the first 12 seconds. All three files for each operation were byte-identical.
