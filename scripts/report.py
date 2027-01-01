"""Regenerate the standalone data view from CSV files and the macOS window log."""
from pathlib import Path
from statistics import median
from math import ceil
import csv,json,re,sys
out = Path(sys.argv[1] if len(sys.argv)>1 else "bench")
def fmt(x): return f"{x:.2f}"
def p(rows,q):
    values=sorted(float(r["total_ms"]) for r in rows)
    return values[ceil(len(values)*q)-1]
stats={}
series={}
for src in ["source","proxy"]:
    stats[src]={}
    series[src]=[]
    runs=[]
    for n in range(1,4):
        path=out/f"{src}-{n}"
        rows=list(csv.DictReader((path/"samples.csv").open()))
        assert "105/105" in (path/"summary.txt").read_text()
        modes={m:[r for r in rows if r["mode"]==m] for m in ["linear","rotate90","seek"]}
        assert [len(r) for r in modes.values()]==[3275,3275,100]
        runs.append(modes)
        series[src].append([[int(r["frame"]),round(float(r["total_ms"]),3)] for r in modes["seek"]])
    for key in runs[0]:
        stats[src][key]=[median(p(run[key],q) for run in runs) for q in (.50,.95)]
        print(src,key,stats[src][key])
    footprints=[int(re.search(r"(\d+)  peak memory footprint",f.read_text())[1]) for f in sorted(out.glob(src+"-*/resource.log"))]
    stats[src]["memory"]=round(median(footprints)/(1024**2),1)
assert all([a[0] for a in s]==[b[0] for b in series["source"][0]] for runs in series.values() for s in runs)
speed=stats["source"]["seek"][1]/stats["proxy"]["seek"][1]
fps=re.search(r"fps=([0-9.]+)",(out/"bundle-check.txt").read_text())[1]
table=""
for k,title in [('linear','Sequential read'),('rotate90','90° rotation'),('seek','Random seek')]:
    table+="<tr><th>"+title+"</th>"+''.join(f'<td>{fmt(v)}</td>' for s in stats.values() for v in s[k])+"</tr>"
html="""<!doctype html><html lang="en"><meta charset="utf-8"><meta name="viewport" content="width=device-width,initial-scale=1">
<title>Rust Video Engine · Apple M4 Pro benchmark</title>
<style>
*{box-sizing:border-box}body{margin:auto;max-width:1060px;padding:32px 24px 55px;background:#101417;color:#f1f4f5;font:16px/1.52 -apple-system,BlinkMacSystemFont,Arial,sans-serif;font-variant-numeric:tabular-nums}
header,.row,.legend{display:flex;justify-content:space-between;align-items:center;flex-wrap:wrap;gap:12px}
header{border-bottom:1px solid #354046;padding-bottom:15px}header strong{letter-spacing:.08em;font-size:14px}small,p,footer{color:#acbec5}h1{font-size:clamp(28px,4vw,43px);line-height:1.16;letter-spacing:-.035em;margin:22px 0 12px}h2{font-size:21px;letter-spacing:-.02em;margin:0}p{margin:8px 0 14px}b,.gold{color:#ffca65}h1 span{white-space:nowrap}.teal,a{color:#63e4cd}section{background:#192125;border:1px solid #2a373c;border-radius:16px;padding:22px;margin:18px 0}
.grid{display:grid;grid-template-columns:1.6fr 1fr;gap:28px;align-items:center;margin-top:25px}video{width:100%;max-height:320px;display:block;background:black;border-radius:12px}small{font-size:13px}.legend{justify-content:start;gap:22px;font-weight:600;font-size:14px;margin:16px 0 4px}
select{color:white;border-radius:8px;border:1px solid #627479;background:#213036;font:inherit;padding:5px 10px}svg{display:block;width:100%;overflow:visible}text{font:13px sans-serif;fill:#b4c4c9}table{border-collapse:collapse;width:100%;text-align:right;margin:18px 0}td,th{padding:8px 5px;border-bottom:1px solid #334145}th:first-child{text-align:left}footer{font-size:14px}a{margin-right:12px}#point{display:block;min-height:22px}input{width:100%;accent-color:#63e4cd}
@media(max-width:660px){.grid{grid-template-columns:1fr;gap:6px}body{padding:18px 11px}section{padding:14px}table{font-size:13px}header small{font-size:12px}text{font-size:17px}}
</style>
<header><strong>RUST VIDEO ENGINE</strong><small>Apple M4 Pro · macOS 27.2 · FFmpeg 8.1.1 · wgpu / Metal</small></header>
<div class="grid"><div>
<h1>Proxy seek latency fell from <span class="gold">@SRC ms</span> to <span class="teal">@PROXY ms</span></h1>
<p>The original took @SPEED times as long to seek at p95. Use the proxy while dragging and the original to inspect details.</p>
<small>H.264 · 1080 × 1920 · 30 fps · 3,305 frames · 110.17 seconds</small>
</div><div><video controls muted playsinline preload="metadata" src="demo.mp4"></video><small>0–3 s original · 3–6 s rotated 90° · 6–9 s from frame 1985</small></div></div>
<section><div class="row"><h2>Latency across 100 seeks</h2><select id="run" aria-label="Select run"><option value="0">Run 1</option><option value="1">Run 2</option><option value="2">Run 3</option></select></div>
<div class="legend"><span class="gold">● Source 1080 × 1920</span><span class="teal">● Proxy 540 × 960</span></div>
<svg viewBox="0 0 900 225" id="chart" role="img" aria-label="Seek latency in milliseconds"></svg>
<input type="range" min="0" max="99" value="0" aria-label="Seek number" id="seek"><output id="point"></output>
<small>Drag to inspect each seek. One frame at 30 fps takes 33.33 ms.</small></section>
<section><h2>Frame latency (ms)</h2><table><thead><tr><th></th><th colspan="2" class="gold">Source</th><th colspan="2" class="teal">Proxy</th></tr><tr><th>Operation</th><th>p50</th><th>p95</th><th>p50</th><th>p95</th></tr></thead><tbody>@TABLE</tbody></table>
<p>Each cell shows the median of three per-run percentiles. Each run includes 3,275 sequential frames per orientation after 30 warmups and 100 seeks after five warmups.</p>
<p>Timing includes four-thread CPU decoding, YUV uploads, BT.709 conversion and rendering through GPU completion. It excludes UI, readback, audio and encoding. Median peak memory footprint was @M1 MiB for the original and @M2 MiB for the proxy.</p>
<p>The window submitted @FPS frames per second over 150 intervals. Display scan-out was not measured. The two files differ in resolution, keyframe interval, bitrate and audio.</p>
<small>All 105 seeks per run matched timestamps and sampled YUV values from sequential decoding. Rotation checks cover six frames at four orientations.</small>
</section>
<footer>Raw data · @FILES <a href="bundle-check.txt">Window log</a></footer>
<script>
const data=@JSON,el=id=>document.getElementById(id),fmt=n=>n.toFixed(2);
function render(){
 const run=+el('run').value,idx=+el('seek').value,src=data.source[run],proxy=data.proxy[run],X=i=>79+i*8.1,Y=ms=>201-ms*.59;
 let lines=[0,33.33,100,200,300].map(n=>'<path d="M79 '+Y(n)+'H881" stroke="'+(n==33.33?'#809397':'#384951')+'" stroke-dasharray="4 3"/><text x="69" y="'+(Y(n)+4)+'" text-anchor="end">'+(n==33.33?'33.33':n)+'</text>').join('');
 lines+='<text x="12" y="13">ms</text><path d="M'+X(idx)+' 15V201" stroke="#97a3a9"/>';
 for(const [arr,color] of [[src,'#ffca65'],[proxy,'#63e4cd']]){
 lines+='<polyline fill="none" stroke-width="2" stroke="'+color+'" points="'+arr.map((p,i)=>X(i)+','+Y(p[1])).join(' ')+'"/><circle cx="'+X(idx)+'" cy="'+Y(arr[idx][1])+'" r="5" fill="'+color+'"/>';}
 el('chart').innerHTML=lines;el('point').textContent='Seek '+(idx+1)+' · Frame '+src[idx][0]+' · Source '+fmt(src[idx][1])+' ms · Proxy '+fmt(proxy[idx][1])+' ms';
}
el('run').onchange=el('seek').oninput=render;render();
</script></html>"""
for k,v in {'SRC':fmt(stats['source']['seek'][1]),'PROXY':fmt(stats['proxy']['seek'][1]),'SPEED':f"{speed:.1f}",'M1':stats['source']['memory'],'M2':stats['proxy']['memory'],'FPS':fps,'TABLE':table,'FILES':' '.join(f'<a href="{s}-{i}/samples.csv">{label} {i}</a>' for s,label in [('source','Source'),('proxy','Proxy')] for i in range(1,4)),'JSON':json.dumps(series)}.items():
    html=html.replace('@'+k,str(v))
(out/'index.html').write_text(html)
