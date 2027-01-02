# P5.6 measurements

[Method and limitations](../p56.md) · [Processes](runs.csv) · [Changes](changes.csv) · [Minutes](minutes.csv)

Before is P5.5 and after is P5.6. Native counts the tracks using VideoToolbox surfaces. All other tracks use software decoding. CPU is process time as a percentage of wall time, with 100% equal to one core. Both memory peaks are in MiB. Gap p95 and maximum gap are in milliseconds. Skips count missing source indices.

## Five minutes per run

![CPU, memory and FPS by track count](results.svg)

| Tracks | Build | Native | Audio Hz | CPU % | RSS | Footprint | FPS | Skipped | Gap p95 | Max gap |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | before | 0 | 24000 | 52.61 | 364.22 | 551.11 | 59.66 | 99 | 17.40 | 743.36 |
| 1 | after | 1 | 24000 | 19.02 | 153.58 | 319.75 | 59.99 | 0 | 18.05 | 52.83 |
| 2 | before | 0 | 24000 | 102.10 | 618.12 | 791.91 | 59.74 | 77 | 17.31 | 226.29 |
| 2 | after | 2 | 24000 | 26.61 | 183.45 | 341.83 | 59.99 | 0 | 17.61 | 63.70 |
| 4 | before | 0 | 24000 | 199.62 | 793.80 | 944.52 | 59.66 | 59 | 17.46 | 308.65 |
| 4 | after | 4 | 24000 | 22.26 | 239.23 | 415.97 | 59.93 | 20 | 18.05 | 125.82 |
| 8 | before | 0 | 48000 | 379.70 | 604.00 | 881.56 | 59.89 | 32 | 17.81 | 106.29 |
| 8 | after | 4 | 48000 | 198.66 | 488.00 | 703.10 | 59.69 | 93 | 17.92 | 306.00 |

## Change from P5.5

Resource savings are relative to P5.5. Negative savings mean higher usage. FPS and skip deltas are P5.6 minus P5.5.

| Tracks | Native | CPU saved (%) | RSS saved (%) | Footprint saved (%) | FPS delta | Skip delta |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 1 | 63.85 | 57.83 | 41.98 | 0.33 | -99 |
| 2 | 2 | 73.94 | 70.32 | 56.83 | 0.26 | -77 |
| 4 | 4 | 88.85 | 69.86 | 55.96 | 0.26 | -39 |
| 8 | 4 | 47.68 | 19.21 | 20.24 | -0.20 | 61 |

## Every presentation interval

| Tracks | P5.5 | P5.6 |
| --- | ---: | ---: |
| 1 | [Before](frames/before-1.csv) | [After](frames/after-1.csv) |
| 2 | [Before](frames/before-2.csv) | [After](frames/after-2.csv) |
| 4 | [Before](frames/before-4.csv) | [After](frames/after-4.csv) |
| 8 | [Before](frames/before-8.csv) | [After](frames/after-8.csv) |

## Additional runs

Audio output rates changed between processes. For each track count, we used the first run with a matching earlier rate on the other build and paired it with the closest such run. Attempt numbers follow execution order within each track count. The [extra processes](extra.csv) are excluded from the paired results above.

| Attempt | Tracks | Build | Native | Audio Hz | CPU % | RSS | Footprint | FPS | Skipped | Gap p95 | Max gap |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 1 | before | 0 | 48000 | 54.85 | 401.52 | 556.20 | 59.38 | 64 | 17.40 | 2067.46 |
| 1 | 4 | before | 0 | 24000 | 201.94 | 781.03 | 998.80 | 59.52 | 123 | 17.45 | 365.14 |
| 2 | 4 | after | 4 | 48000 | 31.99 | 273.05 | 422.02 | 59.60 | 0 | 17.73 | 1998.57 |

- [extra-1-before-1 at 48000 Hz](frames/extra-1-before-1.csv)
- [extra-1-before-4 at 24000 Hz](frames/extra-1-before-4.csv)
- [extra-2-after-4 at 48000 Hz](frames/extra-2-after-4.csv)

## Short selection runs

[Processes](probes.csv) · [Intervals](probe_frames.csv)

These P5.6 runs stop at or past frame 360. They are separate from the sustained measurements above. A late clock correction can jump beyond the requested end.

| Tracks | Build | Native | Audio Hz | CPU % | RSS | Footprint | FPS | Skipped | Gap p95 | Max gap |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | after | 0 | 48000 | 53.49 | 287.97 | 474.25 | 59.81 | 0 | 16.84 | 59.09 |
| 1 | after | 1 | 48000 | 20.59 | 165.73 | 319.11 | 59.80 | 0 | 17.33 | 49.99 |
| 2 | after | 0 | 48000 | 104.55 | 470.97 | 664.99 | 59.80 | 0 | 18.01 | 51.38 |
| 2 | after | 1 | 48000 | 58.81 | 316.62 | 502.61 | 59.82 | 0 | 17.31 | 50.55 |
| 2 | after | 2 | 48000 | 28.95 | 190.75 | 362.11 | 59.80 | 0 | 17.77 | 58.87 |
| 4 | after | 0 | 48000 | 201.09 | 725.36 | 955.08 | 59.81 | 0 | 18.41 | 60.94 |
| 4 | after | 1 | 48000 | 152.80 | 552.20 | 764.14 | 59.80 | 0 | 17.13 | 54.37 |
| 4 | after | 2 | 48000 | 107.47 | 434.09 | 632.86 | 59.81 | 0 | 18.28 | 51.76 |
| 4 | after | 4 | 48000 | 37.65 | 214.08 | 389.25 | 59.78 | 0 | 17.41 | 45.46 |
| 8 | after | 0 | 48000 | 355.59 | 568.84 | 845.56 | 59.81 | 0 | 17.75 | 72.54 |
| 8 | after | 1 | 48000 | 316.59 | 538.86 | 802.24 | 59.60 | 0 | 17.20 | 80.98 |
| 8 | after | 2 | 48000 | 272.63 | 498.27 | 748.70 | 59.81 | 0 | 17.73 | 62.91 |
| 8 | after | 4 | 48000 | 192.12 | 432.62 | 644.38 | 59.82 | 0 | 16.84 | 62.98 |
| 8 | after | 8 | 48000 | 26.52 | 349.30 | 502.45 | 2.22 | 352 | 1221.75 | 1221.75 |
