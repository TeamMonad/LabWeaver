#!/usr/bin/env python3
"""分析 sensor_readings_365.csv（仅标准库）。

输出:
  daily_sensor_365.csv  原值 + 7日滑动均值 + 稳健z分数
  monthly_summary.csv   逐月 均值/最低/最高
  anomalies.csv         稳健异常点 (|robust z| > 3.5, 基于7日窗口MAD)
  report.html           中文报告, 内嵌SVG趋势图
"""
import csv
import datetime
import html
import statistics
from pathlib import Path

HERE = Path(__file__).parent
SRC = HERE / "sensor_readings_365.csv"
METRICS = [
    ("temp_c", "温度 (°C)"),
    ("humidity_pct", "湿度 (%)"),
    ("co2_ppm", "CO₂ (ppm)"),
]
Z_THRESH = 3.5  # 稳健z分数阈值
WINDOW = 7


def median(xs):
    return statistics.median(xs)


def mad(xs):
    m = median(xs)
    return median([abs(x - m) for x in xs])


def rolling_mean(values, i, w=WINDOW):
    lo = max(0, i - w + 1)
    win = values[lo : i + 1]
    return sum(win) / len(win)


def robust_z(values, i):
    """以截至第i日(含)的7日窗口计算 MAD 稳健 z 分数: 0.6745*(x-median)/MAD."""
    lo = max(0, i - WINDOW + 1)
    win = values[lo : i + 1]
    if len(win) < 5:  # 数据不足时不作判断
        return None
    med = median(win)
    m = mad(win)
    x = values[i]
    if m == 0:
        # 退化: 用窗口内平均绝对偏差兜底
        mad_n = statistics.mean([abs(v - med) for v in win])
        if mad_n == 0:
            return 0.0
        return 0.6745 * (x - med) / mad_n
    return 0.6745 * (x - med) / m


def load():
    rows = []
    with SRC.open(newline="", encoding="utf-8") as f:
        for r in csv.DictReader(f):
            rows.append(
                {
                    "date": r["date"],
                    "temp_c": float(r["temp_c"]),
                    "humidity_pct": float(r["humidity_pct"]),
                    "co2_ppm": float(r["co2_ppm"]),
                }
            )
    rows.sort(key=lambda r: r["date"])
    return rows


def main():
    rows = load()
    n = len(rows)
    dates = [r["date"] for r in rows]
    print(f"输入行数: {n}, 日期范围: {dates[0]} ~ {dates[-1]}")

    series = {key: [r[key] for r in rows] for key, _ in METRICS}

    # ---- 逐日 7 日滑动均值 + 稳健 z ----
    daily_path = HERE / "daily_sensor_365.csv"
    with daily_path.open("w", newline="", encoding="utf-8") as f:
        w = csv.writer(f)
        header = ["date"]
        for key, _ in METRICS:
            header += [f"{key}_ma7", f"{key}_rz"]
        w.writerow(header)
        for i, r in enumerate(rows):
            line = [r["date"]]
            for key, _ in METRICS:
                vals = series[key]
                line += [f"{rolling_mean(vals, i):.3f}", fmt_z(robust_z(vals, i))]
            w.writerow(line)

    # ---- 逐月统计 ----
    months = {}
    for r in rows:
        months.setdefault(r["date"][:7], []).append(r)
    monthly_path = HERE / "monthly_summary.csv"
    with monthly_path.open("w", newline="", encoding="utf-8") as f:
        w = csv.writer(f)
        header = ["month", "days"]
        for key, _ in METRICS:
            header += [f"{key}_mean", f"{key}_min", f"{key}_max"]
        w.writerow(header)
        for m in sorted(months):
            line = [m, len(months[m])]
            for key, _ in METRICS:
                vals = [r[key] for r in months[m]]
                line += [
                    f"{statistics.mean(vals):.2f}",
                    f"{min(vals):.2f}",
                    f"{max(vals):.2f}",
                ]
            w.writerow(line)

    # ---- 异常检测 (稳健z分数 |z| > Z_THRESH) ----
    anomalies = []  # (date, key, value, ma7, z)
    for key, label in METRICS:
        vals = series[key]
        for i in range(n):
            z = robust_z(vals, i)
            if z is not None and abs(z) > Z_THRESH:
                anomalies.append((dates[i], key, vals[i], rolling_mean(vals, i), z))
    anomalies.sort(key=lambda a: (a[0], a[1]))

    anomalies_path = HERE / "anomalies.csv"
    with anomalies_path.open("w", newline="", encoding="utf-8") as f:
        w = csv.writer(f)
        w.writerow(["date", "metric", "value", "ma7", "robust_z"])
        for a in anomalies:
            w.writerow([a[0], a[1], f"{a[2]:.2f}", f"{a[3]:.3f}", f"{a[4]:.2f}"])

    print(f"异常点: {len(anomalies)}")
    for a in anomalies:
        print(f"  {a[0]} {a[1]} = {a[2]:.2f} (7日均 {a[3]:.2f}, 稳健z {a[4]:.2f})")

    # ---- 关键结论 ----
    month_stat = {}
    for m in sorted(months):
        month_stat[m] = {
            key: statistics.mean([r[key] for r in months[m]]) for key, _ in METRICS
        }
    warmest = max(month_stat, key=lambda m: month_stat[m]["temp_c"])
    coldest = min(month_stat, key=lambda m: month_stat[m]["temp_c"])
    print(f"最暖月份: {warmest} ({month_stat[warmest]['temp_c']:.2f}°C)")
    print(f"最冷月份: {coldest} ({month_stat[coldest]['temp_c']:.2f}°C)")

    build_report(rows, series, months, month_stat, anomalies,
                 warmest, coldest, n, dates)
    print("已生成: daily_sensor_365.csv, monthly_summary.csv, anomalies.csv, report.html")


def fmt_z(z):
    return "" if z is None else f"{z:.2f}"


# ---------------- SVG ----------------
def svg_chart(dates, vals, anomalies, label, unit, width=900, height=260, pad=55):
    """原值折线 + 7日均线 + 异常点标记, 返回SVG字符串."""
    ma = [rolling_mean(vals, i) for i in range(len(vals))]
    v_lo = min(min(vals), min(ma))
    v_hi = max(max(vals), max(ma))
    span = (v_hi - v_lo) or 1.0
    v_lo -= span * 0.08
    v_hi += span * 0.08
    span = v_hi - v_lo

    def X(i):
        return pad + i * (width - 2 * pad) / (len(vals) - 1)

    def Y(v):
        return height - pad + (v_lo - v) * (height - 2 * pad) / span

    parts = [
        f'<svg viewBox="0 0 {width} {height}" xmlns="http://www.w3.org/2000/svg" role="img">',
        f'<rect width="{width}" height="{height}" fill="#fafafa" stroke="#ddd"/>',
    ]
    # 网格与Y轴刻度
    for k in range(5):
        v = v_lo + span * k / 4
        y = Y(v)
        parts.append(
            f'<line x1="{pad}" y1="{y:.1f}" x2="{width-pad}" y2="{y:.1f}" stroke="#eee"/>'
        )
        parts.append(
            f'<text x="{pad-6}" y="{y+4:.1f}" font-size="10" text-anchor="end" fill="#666">{v:.1f}</text>'
        )
    # X轴月份刻度
    for m_idx, d in enumerate(dates):
        if d.endswith("-01"):
            x = X(m_idx)
            parts.append(
                f'<line x1="{x:.1f}" y1="{pad-10}" x2="{x:.1f}" y2="{height-pad}" stroke="#eee"/>'
            )
            parts.append(
                f'<text x="{x:.1f}" y="{height-pad+16}" font-size="10" text-anchor="middle" fill="#666">{d[5:7]}月</text>'
            )
    # 原值细线
    pts = " ".join(f"{X(i):.1f},{Y(v):.1f}" for i, v in enumerate(vals))
    parts.append(f'<polyline points="{pts}" fill="none" stroke="#9ecae1" stroke-width="1"/>')
    # 7日均线
    pts = " ".join(f"{X(i):.1f},{Y(v):.1f}" for i, v in enumerate(ma))
    parts.append(
        f'<polyline points="{pts}" fill="none" stroke="#2171b5" stroke-width="2"/>'
    )
    # 异常点（传入的 anomalies 已按本指标过滤）
    idx_by_date = {d: i for i, d in enumerate(dates)}
    for a in anomalies:
        if a[0] in idx_by_date:
            i = idx_by_date[a[0]]
            x, y = X(i), Y(vals[i])
            parts.append(
                f'<circle cx="{x:.1f}" cy="{y:.1f}" r="5" fill="#d62728" stroke="#fff" stroke-width="1">'
                f'<title>{a[0]}: {a[2]}{unit} (稳健z={a[4]:.2f})</title></circle>'
            )
    parts.append(
        f'<text x="{pad}" y="16" font-size="13" fill="#333">{html.escape(label)}'
        f' <tspan fill="#9ecae1">— 原值</tspan>'
        f' <tspan fill="#2171b5">— 7日滑动均值</tspan>'
        f' <tspan fill="#d62728">● 异常点</tspan></text>'
    )
    parts.append("</svg>")
    return "\n".join(parts)


def build_report(rows, series, months, month_stat, anomalies,
                 warmest, coldest, n, dates):
    labels = dict(METRICS)
    charts = []
    for key, label in METRICS:
        ann = [a for a in anomalies if a[1] == key]
        charts.append(svg_chart(dates, series[key], ann, label, key))

    # 异常表格
    if anomalies:
        rows_html = "\n".join(
            f"<tr><td>{a[0]}</td><td>{html.escape(labels[a[1]])}</td>"
            f"<td>{a[2]:.2f}</td><td>{a[3]:.2f}</td><td>{a[4]:.2f}</td></tr>"
            for a in anomalies
        )
        anomaly_html = (
            f"<p>共检出 <b>{len(anomalies)}</b> 个稳健异常点（|稳健z| &gt; {Z_THRESH}，"
            "基于7日窗口中位数与MAD）：</p>"
            f'<table><thead><tr><th>日期</th><th>指标</th><th>观测值</th>'
            f"<th>7日均值</th><th>稳健z</th></tr></thead><tbody>{rows_html}</tbody></table>"
        )
    else:
        anomaly_html = (
            f"<p><b>三项指标均未检出稳健异常</b>（阈值 |稳健z| &gt; {Z_THRESH}，"
            "基于7日窗口中位数与MAD）——数据整体平滑，如实记录为“没有异常”。</p>"
        )

    # 月度表格
    m_rows = []
    for m in sorted(months):
        cells = "".join(
            f"<td>{month_stat[m][key]:.2f}</td><td>{min(r[key] for r in months[m]):.2f}</td>"
            f"<td>{max(r[key] for r in months[m]):.2f}</td>"
            for key, _ in METRICS
        )
        m_rows.append(f"<tr><td>{m}</td><td>{len(months[m])}</td>{cells}</tr>")
    metric_th = "".join(
        f"<th>{lab} 均值</th><th>最低</th><th>最高</th>" for _, lab in METRICS
    )

    concl = f"""
<h2>关键结论</h2>
<ul>
<li>数据覆盖 <b>{dates[0]} 至 {dates[-1]}</b>，共 <b>{n}</b> 天。</li>
<li>最暖月份为 <b>{warmest}</b>（月均温 {month_stat[warmest]['temp_c']:.2f} °C）；
最冷月份为 <b>{coldest}</b>（月均温 {month_stat[coldest]['temp_c']:.2f} °C）。</li>
<li>温度全年极值：最低 {min(series['temp_c']):.2f} °C，最高 {max(series['temp_c']):.2f} °C。</li>
<li>CO₂ 全年范围 {min(series['co2_ppm']):.0f}–{max(series['co2_ppm']):.0f} ppm，
湿度范围 {min(series['humidity_pct']):.0f}–{max(series['humidity_pct']):.0f} %。</li>
</ul>
<h2>异常检测结论</h2>
{anomaly_html}
<p>方法：逐指标以截至当日的7日窗口计算中位数与 MAD（中位绝对偏差），
稳健 z = 0.6745 × (观测值 − 中位数) / MAD，|z| &gt; {Z_THRESH} 判为异常；
异常点在下图中以红点标出。</p>
"""

    html_doc = f"""<!DOCTYPE html>
<html lang="zh-CN">
<head>
<meta charset="utf-8">
<title>2025 年环境传感数据年度报告</title>
<style>
body {{ font-family: "PingFang SC","Microsoft YaHei",sans-serif; margin: 2rem auto;
       max-width: 960px; color: #222; line-height: 1.6; }}
h1 {{ border-bottom: 2px solid #2171b5; padding-bottom: .3rem; }}
table {{ border-collapse: collapse; width: 100%; margin: 1rem 0; font-size: 13px; }}
th, td {{ border: 1px solid #ccc; padding: 4px 8px; text-align: right; }}
th {{ background: #f0f4f8; }}
td:first-child, th:first-child {{ text-align: left; }}
svg {{ width: 100%; margin: 1rem 0; }}
footer {{ color: #888; font-size: 12px; margin-top: 2rem; }}
</style>
</head>
<body>
<h1>2025 年环境传感数据年度报告</h1>
<p>数据源：sensor_readings_365.csv（365 天合成数据，无个人信息）。
所有数值与图形均由 analyze.py（纯 Python 标准库）真实计算生成。</p>
{concl}
<h2>趋势图（原值 + 7日滑动均值 + 异常点）</h2>
{''.join(charts)}
<h2>逐月统计</h2>
<table><thead><tr><th>月份</th><th>天数</th>{metric_th}</tr></thead>
<tbody>
{''.join(m_rows)}
</tbody></table>
<footer>由 analyze.py 自动生成 · 仅使用 Python 标准库</footer>
</body>
</html>
"""
    (HERE / "report.html").write_text(html_doc, encoding="utf-8")


if __name__ == "__main__":
    main()