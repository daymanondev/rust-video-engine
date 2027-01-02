"""Plot the worst presentation interval in each second of the long traces."""

from math import ceil


def plot(frames, path, candidate):
    data = {}
    for row in frames:
        if row["source"] not in ("loop", "continuous"):
            continue
        second = (int(row["frame"]) - 1) // 60
        key = row["source"], row["build"], min(second, 29)
        data[key] = max(data.get(key, 0), float(row["gap_ms"]))
    step = max(10, 5 * ceil(max(data.values()) / 20))
    colors = ("#516684", "#00796A")
    svg = ['<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1040 660" width="1040" height="660">',
           '<title>Longest presentation gap per timeline second, in milliseconds</title>',
           '<rect width="1040" height="660" fill="#ffffff"/>',
           '<g font-family="Helvetica Neue, Arial, sans-serif" fill="#122740">']

    def label(x, y, text, size=15, weight=400, align="start"):
        svg.append(f'<text x="{x}" y="{y}" font-size="{size}" font-weight="{weight}" '
                   f'text-anchor="{align}">{text}</text>')

    def line(y, dash="none", color="#D8E0EA"):
        svg.append(f'<path d="M72 {y:.2f}H1002" stroke="{color}" stroke-dasharray="{dash}"/>')

    label(34, 43, "Longest presentation gap per second", 26, 700)
    label(34, 72, "Milliseconds   /   8 tracks at 60 FPS   /   Lower is better", 16)
    for i, version in enumerate(("P5.4", candidate)):
        x = 658 + 112 * i
        svg.append(f'<rect x="{x}" y="34" width="15" height="15" fill="{colors[i]}"/>')
        label(x + 24, 48, version, 16, 600)
    for panel, (source, title) in enumerate((("loop", "Eight derived files with cuts at 12 and 24 seconds"),
                                            ("continuous", "NASA eclipse animation with continuous playback"))):
        bottom = 315 + panel * 260
        label(34, bottom - 195, title, 19, 600)
        for tick in range(5):
            y = bottom - tick * 42
            line(y)
            label(60, y + 5, tick * step, align="end")
        for sec in range(30):
            x = 72 + 31 * sec
            if sec == 0 or (sec + 1) % 5 == 0:
                label(x + 15, bottom + 23, sec + 1, align="middle")
            for i, build in enumerate(("before", "after")):
                gap = data.get((source, build, sec))
                if gap is not None:
                    h = gap * 42 / step
                    svg.append(f'<rect x="{x + 4 + i * 12}" y="{bottom - h:.2f}" width="10" '
                               f'height="{h:.2f}" fill="{colors[i]}"><title>Second {sec + 1}, '
                               f'{build}, {gap:.2f} ms</title></rect>')
        line(bottom - 25 * 42 / step, "5 4", "#B4490C")
    label(34, 637, "Timeline second   /   Includes startup   /   Dashed line at 25 ms   /   One process per build and source")
    svg.append("</g></svg>")
    path.write_text("\n".join(svg) + "\n", encoding="utf-8")
