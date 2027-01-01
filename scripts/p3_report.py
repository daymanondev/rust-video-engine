"""Local report for the P3 30 fps reference workload. No network or video embedding."""
import csv
import math
import re
import sys
from pathlib import Path
from statistics import median

root = Path(sys.argv[1])
runs = range(1, 4)


def resources(text):
    user, system = re.search(r"real\s+([\d.]+) user\s+([\d.]+) sys", text).groups()
    rss = re.search(r"(\d+)\s+maximum resident set size", text)[1]
    return float(user) + float(system), int(rss) / 2**20


def percentile(values, pct=95):
    return sorted(values)[math.ceil(len(values) * pct / 100) - 1]


def aggregate(rows):
    return [median(column) for column in zip(*rows)]


def load(group, i):
    with (root / f"{group}-{i}" / "samples.csv").open() as f:
        return list(csv.DictReader(f))


groups = ("base", "vt", "cpu4k", "vt4k", "interaction")
data = {(g, i): load(g, i) for g in groups for i in runs}


def measure(group, mode):
    rows = []
    for i in runs:
        samples = [r for r in data[group, i] if r["mode"] == mode]
        ms = [float(r["total_ms"]) for r in samples]
        n = (330 if "4k" in group else 3275) if mode == "linear" else 100
        if len(ms) != n:
            raise ValueError(f"Incomplete reference trace {group} {i} {mode}")
        rows.append((percentile(ms, 50), percentile(ms), sum(x > 1000/30 for x in ms),
                     sum(int(r.get("hit", 0)) for r in samples)))
    return aggregate(rows)


def table(head, rows):
    def row(tag, cells):
        return "<tr>" + "".join(f"<{tag}>{v}</{tag}>" for v in cells) + "</tr>"
    return ('<div class="wrap"><table>' + row("th", head)
            + "".join(row("td", r) for r in rows) + "</table></div>")


edit = []
for mode, name in zip(("seek", "drag", "release", "direct", "cache"),
                      ("P2 · Tua xa trên bản gốc", "P3 · Kéo bằng proxy", "P3 · Thả về bản gốc",
                       "Tua gần · Tắt cache", "Tua gần · Bật cache")):
    mid, high, late, hits = measure("base" if mode == "seek" else "interaction", mode)
    edit.append([name, f"{mid:.2f}", f"{high:.2f}", late, hits])
    print(name, mid, high, late, hits)

bars = ""
for title, a, b in [("Kéo xa", 0, 1), ("Tua qua lại", 3, 4)]:
    old, new = float(edit[a][2]), float(edit[b][2])
    bars += f"<article><strong>{title}</strong><b>{old/new:.1f}×</b>"
    for cls, label, v in [("old", "Trước", old), ("new", "Sau", new)]:
        bars += f'<div class="bar">{label}<i class="{cls}" style="width:{100*v/max(old,new)}%"></i>{v:.2f} ms</div>'
    bars += "</article>"

decoders = []
for g, name in zip(groups, ("H.264 · CPU (P2)", "H.264 · VT", "HEVC 4K · CPU", "HEVC 4K · VT")):
    mid, high, late, _ = measure(g, "linear")
    seek = measure(g, "seek")[1]
    cpu, rss = aggregate(resources((root / f"{g}-{i}/resource.log").read_text()) for i in runs)
    decoders.append([name, f"{mid:.2f}", f"{high:.2f}", late, f"{seek:.2f}", f"{cpu:.2f}", f"{rss:.1f}"])
    print(decoders[-1])

players = []
for version, name in [("before", "P2"), ("after", "P3")]:
    rows = []
    for i in runs:
        text = (root / f"player-{version}-{i}.txt").read_text()
        if version == "after" and "source 1985 restored" not in text:
            raise ValueError("Missing source restoration")
        metrics = dict(re.findall(r"(\w+)=([\d.]+)", text))
        rows.append([float(metrics[k]) for k in ("fps", "gaps_p95", "gaps_over_50ms")] + list(resources(text)))
    fps, gap, _, cpu, rss = aggregate(rows)
    players.append([name, f"{fps:.3f}", f"{gap:.2f}", int(sum(r[2] for r in rows)), f"{cpu:.2f}", f"{rss:.1f}"])
    print(players[-1])

gpu = []
for g, size in [("gpu", "1080 × 1920"), ("gpu4k", "2160 × 3840")]:
    timings = []
    for i in runs:
        with (root / f"{g}-{i}.csv").open() as f:
            ms = [float(r["render_ms"]) for r in csv.DictReader(f)]
        if len(ms) != 100 or min(ms) <= 0:
            raise ValueError("Missing GPU timestamps")
        timings.append((percentile(ms, 50), percentile(ms)))
    mid, high = aggregate(timings)
    gpu.append(f"{size} · p50 {mid:.3f} ms · p95 {high:.3f} ms")
    print(gpu[-1])

html = """<!doctype html><html lang="vi"><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>P3 · Rust Video Engine</title>
<style>
body{margin:auto;padding:4vw;max-width:960px;background:#f5f7f9;color:#132841;font:16px/1.55 system-ui}
header,strong{font-weight:700}header{letter-spacing:2px;color:#067664}h1{font-size:clamp(28px,4vw,43px);line-height:1.14;margin:18px 0}
h2{margin:36px 0 12px;font-size:21px}p{color:#40556a}section{display:grid;grid-template-columns:repeat(auto-fit,minmax(288px,1fr));gap:14px}
article,.wrap{background:white;border:1px solid #dfe6ed;border-radius:15px;padding:16px;overflow:auto}
b{float:right;color:#067664;font-size:21px}.bar{display:grid;grid-template-columns:56px auto 83px;align-items:center;font-size:14px;margin-top:14px}
i{height:12px;border-radius:3px}.old{background:#8c9cb1}.new{background:#009379}
table{border-collapse:collapse;width:100%;font-size:14px;white-space:nowrap;font-variant-numeric:tabular-nums}
td,th{text-align:right;padding:9px;border-bottom:1px solid #ecf0f4}th{color:#537089}td:first-child,th:first-child{text-align:left}
</style><header>RUST VIDEO ENGINE &nbsp; / &nbsp; P3</header>
"""
html += f"""
<h1>Kéo thanh thời gian và xem lại từng khung hình</h1>
<p>H.264 · 1080 × 1920 · 30 fps · 3.305 khung hình. Trung vị của ba lượt đo tại máy.
Mỗi thanh biểu diễn độ trễ p95. Trong 100 yêu cầu, 95 yêu cầu hoàn tất trong thời gian này hoặc nhanh hơn.</p>
<section>{bars}</section>
<h2>Phản hồi của engine · mili giây</h2>
{table(["Thao tác","p50","p95","> 33,33 ms / 100","Lấy từ cache / 100"],edit)}
<p>Đo từ lúc đọc đến khi Metal hoàn tất vẽ ở kích thước gốc, chưa tính hàng đợi giao diện và màn hình.
Khi kéo dùng proxy 540 × 960 với tối đa 15 hình giữa các khung hình khóa. Khi thả, giải mã đúng hình gốc tại cùng vị trí.
Tua gần gồm bốn lượt, mỗi lượt tiến 15 rồi lùi 10 hình, không đọc trước khi rảnh. Kiểm tra thời điểm và mẫu điểm ảnh trên cả ba kênh YUV.</p>
<h2>Phát trong cửa sổ macOS</h2>
{table(["Phiên bản","fps","p95 giữa hai lần gửi (ms)","> 50 ms / 450","CPU (s)","RSS đỉnh (MiB)"],players)}
<p>Mỗi lượt phát 151 hình, xoay hai lần rồi tua đến hình 1985. Đếm tổng khoảng cách quá 50 ms trong ba lượt gửi hình.
Số này không đo được số hình màn hình thực sự bỏ qua. Bộ nhớ gồm cả bộ giải mã và cache.</p>
<h2>Giải mã trực tiếp · CPU và VideoToolbox (VT)</h2>
{table(["Nguồn","Phát p50 (ms)","Phát p95 (ms)","> 33,33 ms","Tua p95 (ms)","CPU (s)","RSS đỉnh (MiB)"],decoders)}
<p>HEVC 4K là 12 giây đầu phóng lớn và mã hóa lại. Mỗi lượt đo phát tuần tự còn 3.275 hình H.264 hoặc 330 hình HEVC sau khi làm nóng.
CPU là tổng giây xử lý của tiến trình ở chế độ người dùng và hệ thống cho cả phát, xoay và tua. RSS là bộ nhớ thường trú tối đa của tiến trình.
Đường VT vẫn chuyển dữ liệu qua CPU trước khi tải lên GPU.</p>
<h2>Thời gian GPU vẽ riêng một khung hình</h2><p>{'<br>'.join(gpu)}</p>
<p>Đo bằng dấu thời gian Metal trên khung hình đầu đã có trong bộ nhớ GPU. Mỗi lượt đo 100 lần sau 10 lần làm nóng. Không gồm giải mã, tải dữ liệu hay hiển thị.</p>
</html>"""
(root / "index.html").write_text(html, encoding="utf-8")
