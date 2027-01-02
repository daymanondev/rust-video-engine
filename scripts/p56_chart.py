"""Paired process measurements on zero-based scales, with exact FPS labels."""

from math import ceil


def chart(runs, path):
    colors = {'before': '#485F80', 'after': '#007669'}
    labels = {'before': 'P5.5', 'after': 'P5.6'}
    svg = ['<svg xmlns="http://www.w3.org/2000/svg" width="1080" height="618" viewBox="0 0 1080 618">',
           '<title>Five minutes of 4K60 playback per process</title>',
           '<desc>CPU and peak resident memory bars start at zero. FPS and skipped frames are listed for each track count.</desc>',
           '<rect width="1080" height="618" fill="white"/>',
           '<g fill="#192F47" font-family="Helvetica Neue, Arial, sans-serif">']

    def text(x, y, label, size=16, weight=400, align='start', color='#192F47'):
        svg.append(f'<text x="{x}" y="{y}" font-size="{size}" font-weight="{weight}" '
                   f'text-anchor="{align}" fill="{color}">{label}</text>')

    def bar(x, y, width, color):
        svg.append(f'<rect x="{x}" y="{y}" width="{width:.2f}" height="15" rx="2" fill="{color}"/>')

    text(34, 46, '4K60 playback over five minutes', 28, 700)
    text(34, 76, 'Apple M4 Pro    /    2160 × 3840 H.264    /    One run per build and track count', 16)
    for x, key in [(842, 'before'), (946, 'after')]:
        bar(x, 34, 18, colors[key])
        text(x + 25, 48, labels[key], 17, 600)
    text(34, 130, 'Tracks', 17, 600)
    text(126, 130, 'Process CPU', 17, 600)
    text(483, 130, 'Peak RSS (MiB)', 17, 600)
    text(906, 130, 'FPS', 17, 600, 'end')
    text(1042, 130, 'Skipped', 17, 600, 'end')
    cpu_max = ceil(max(r['cpu_pct'] for r in runs) / 50) * 50
    ram_max = ceil(max(r['process_rss_mib'] for r in runs) / 100) * 100
    for i, row in enumerate(runs):
        y = 184 + i // 2 * 98 + (i % 2) * 30
        color = colors[row['build']]
        if i % 2 == 0:
            svg.append(f'<path d="M34 {y-37}H1044" stroke="#DFE5EC"/>')
            text(57, y + 15, row['tracks'], 22, 600, 'middle')
        for x, key, limit, fmt in [(126, 'cpu_pct', cpu_max, '{:.1f}%'),
                                   (483, 'process_rss_mib', ram_max, '{:.1f}')]:
            width = row[key] * 247 / limit
            bar(x, y - 13, width, color)
            text(x + round(width) + 9, y, fmt.format(row[key]), 16, 600, color=color)
        text(906, y, f"{row['fps']:.2f}", 17, 600, 'end', color)
        text(1042, y, row['skipped'], 17, 600, 'end', color)
    svg.append('<path d="M34 539H1044" stroke="#DFE5EC"/>')
    text(34, 571, 'CPU uses 100% per core. Both bar scales start at zero. Lower CPU and RSS are better.', 15)
    text(34, 596, 'Each timeline repeats 12-second sections from a 30 FPS source scaled and converted to 60 FPS.', 15)
    svg.append('</g></svg>')
    path.write_text('\n'.join(svg) + '\n', encoding='utf-8')
