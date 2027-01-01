# P4.1 local measurements

See [method and limitations](../p41.md), [playback data](playback.csv), [seek processes](seeks.csv) and [individual submissions](sync.csv).

## Median across six fresh launches per version

Changes are P4.1 minus P4, relative to P4. The final column counts the pairs with a smaller P4.1 value. Higher FPS is preferable up to the 30 fps target.

| Metric | P4 | P4.1 | Change | Relative | Lower in pairs |
|---|---:|---:|---:|---:|---:|
| First picture (ms) | 418.361 | 262.384 | -155.976 | -37.28% | 6 |
| First audio estimate (ms) | 433.530 | 280.608 | -152.922 | -35.27% | 6 |
| Audio setup (ms) | 225.952 | 65.651 | -160.300 | -70.94% | 6 |
| Peak RSS (MiB) | 309.719 | 275.234 | -34.484 | -11.13% | 6 |
| Process CPU (s) | 1.790 | 1.975 | 0.185 | +10.34% | 0 |
| FPS | 29.892 | 29.884 | -0.007 | -0.02% | 2 |
| Gap p95 (ms) | 34.807 | 34.963 | 0.156 | +0.45% | 3 |

## Playback in execution order

First video and first audio are measured from player launch. Audio setup is a component of startup. All three times and the frame interval p95 are in milliseconds.

| Round | Version | First video | First audio | Audio setup | Peak RSS MiB | CPU s | FPS | Gap p95 |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| 1 | P4 | 700.079 | 718.291 | 231.989 | 309.656 | 1.910 | 29.890 | 34.417 |
| 1 | P4.1 | 271.506 | 284.849 | 82.888 | 274.844 | 1.990 | 29.911 | 35.633 |
| 2 | P4.1 | 257.172 | 276.368 | 65.165 | 283.047 | 1.960 | 29.876 | 34.538 |
| 2 | P4 | 414.002 | 428.842 | 214.885 | 310.844 | 1.740 | 29.325 | 35.162 |
| 3 | P4 | 455.932 | 474.959 | 229.864 | 300.125 | 2.030 | 29.300 | 38.536 |
| 3 | P4.1 | 282.517 | 303.869 | 66.138 | 277.828 | 2.080 | 29.864 | 34.943 |
| 4 | P4.1 | 253.137 | 272.515 | 62.606 | 271.938 | 1.910 | 29.878 | 35.461 |
| 4 | P4 | 417.843 | 434.532 | 222.598 | 309.781 | 1.700 | 29.893 | 34.236 |
| 5 | P4 | 418.878 | 432.529 | 224.215 | 312.453 | 1.840 | 29.907 | 34.882 |
| 5 | P4.1 | 267.596 | 285.173 | 67.964 | 271.609 | 2.030 | 29.891 | 34.984 |
| 6 | P4.1 | 252.431 | 265.232 | 63.346 | 275.625 | 1.800 | 29.919 | 34.420 |
| 6 | P4 | 408.589 | 422.035 | 227.689 | 309.000 | 1.630 | 29.911 | 34.732 |

## Playing seeks

One process per row with 360 offset samples and three seeks. Time columns are in milliseconds. P4 has no rolling buffer counters. The final two columns count callback buffers waiting for the initial sample after a start or seek and buffers missed during ongoing playback.

| Run | Peak RSS MiB | Seek p50 | Offset p95 | Max offset | Over 1 frame | Skipped | Waits | Underruns |
|---|---:|---:|---:|---:|---:|---:|---:|---:|
| P4 source 1 | 327.891 | 50.710 | 2.250 | 3.106 | 0 | 0 | – | – |
| P4.1 source 1 | 271.750 | 48.132 | 2.682 | 70.286 | 8 | 2 | 0 | 0 |
| P4.1 mix 1 | 287.031 | 43.981 | 2.400 | 3.537 | 0 | 0 | 0 | 0 |
| P4 mix 1 | 333.812 | 47.863 | 2.453 | 3.493 | 0 | 0 | – | – |
| P4.1 source 2 | 275.375 | 57.550 | 2.288 | 2.915 | 0 | 0 | 0 | 0 |
| P4 source 2 | 323.375 | 46.865 | 2.437 | 3.428 | 0 | 0 | – | – |
| P4 source 3 | 330.953 | 55.427 | 3.013 | 4.044 | 0 | 0 | – | – |
| P4.1 source 3 | 279.453 | 42.743 | 3.435 | 4.677 | 0 | 0 | 0 | 0 |
