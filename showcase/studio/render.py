#!/usr/bin/env python3
"""LabWeaver 宣传片可复用渲染工程（《从课堂到科研》）。

源素材：$LW_FILM_ROOT/safe/<scene-id>/01.png|jpg…（或 .mp4）+ notes.txt
产物：$LW_FILM_ROOT/final/{story,classroom,xv6,network,gpu,ai}.{mp4,jpg,vtt}
      + LabWeaver.pptx。F/final/*.zip 由各实验作者制作，本工程从不生成或覆盖 zip。

模式：
  check    校验素材与声明（--final 时缺素材/声明未核验直接失败，不出片）
  selftest 用明确标注的合成抽象帧离线自测（产物进 raw/selftest/，绝不冒充真实素材）
  render   正式渲染（--final 语义：素材或 claimsVerified 不满足则拒绝）
  pptx     生成中文介绍 PPTX（--selftest / --final 二选一）

本地神经中文 TTS：预生成 wav 覆盖 > Piper 超文 chaowen（数据集 CC0，许可见
TTS_LICENSES.md）> espeak-ng 兜底 > 静默估时（字幕承载全文，报告会明示）。
录屏优先：场景目录有 .mp4 时整段用动态录屏（按序偏移取段），静帧仅作无录屏备选。
不克隆、不上传任何素材。环境隔离见 requirements.txt 与 README.md。
"""
import argparse, hashlib, json, os, re, shutil, subprocess, sys, wave
from pathlib import Path

STUDIO = Path(__file__).resolve().parent
F = Path(os.environ.get("LW_FILM_ROOT", "/var/tmp/lw-film"))
SAFE, FINAL, RAW = F / "safe", F / "final", F / "raw"
FRAME_EXT = {".png", ".jpg", ".jpeg", ".webp"}
VIDEO_EXT = {".mp4", ".mov", ".webm"}
INK = (8, 32, 57)
MINT = (94, 234, 212)
SCENE_IDS = ["classroom", "xv6", "network", "gpu", "ai"]
FILM_IDS = ["story"] + SCENE_IDS

# ---------------------------------------------------------------- 基础工具
def ffmpeg_exe():
    if os.environ.get("LW_FFMPEG"):
        return os.environ["LW_FFMPEG"]
    try:
        import imageio_ffmpeg
        return imageio_ffmpeg.get_ffmpeg_exe()
    except Exception:
        p = shutil.which("ffmpeg")
        if p: return p
        raise SystemExit("找不到 ffmpeg：装隔离环境（requirements.txt）或设 LW_FFMPEG")

def run(cmd, **kw):
    print("+", " ".join(str(c) for c in cmd[:6]), "..." if len(cmd) > 6 else "")
    r = subprocess.run(cmd, capture_output=True, text=True, **kw)
    if r.returncode != 0:
        print(r.stderr[-4000:]); raise SystemExit(f"命令失败 rc={r.returncode}: {cmd[0]}")
    return r

_font_cache = {}
def font(size, mono=False):
    key = (size, mono)
    if key in _font_cache: return _font_cache[key]
    from PIL import ImageFont
    cands = (["/usr/share/fonts/truetype/noto/NotoSansMono-Regular.ttf",
              "/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc"] if mono else
             ["/usr/share/fonts/truetype/wqy/wqy-zenhei.ttc",
              "/usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf",
              "/usr/share/fonts/truetype/noto/NotoSansMono-Regular.ttf"])
    for c in cands:
        if Path(c).exists():
            try:
                f = ImageFont.truetype(c, size); _font_cache[key] = f; return f
            except Exception: pass
    f = ImageFont.load_default(); _font_cache[key] = f; return f

def wrap_px(draw, text, fnt, max_w):
    """英文/数字整词不断（xv6-student:、main.cpp 等），CJK 按字断。"""
    units = re.findall(r"[A-Za-z0-9_.\-/:]+|.", text)
    lines, cur = [], ""
    for u in units:
        if draw.textlength(u, font=fnt) > max_w:  # 单词超宽才硬断
            for ch in u:
                if draw.textlength(cur + ch, font=fnt) <= max_w or not cur: cur += ch
                else: lines.append(cur); cur = ch
        elif draw.textlength(cur + u, font=fnt) <= max_w or not cur:
            cur += u
        else:
            lines.append(cur); cur = u
    if cur: lines.append(cur)
    return lines

def load_storyboard():
    return json.loads((STUDIO / "storyboard.json").read_text(encoding="utf-8"))

# ---------------------------------------------------------------- 素材校验
def list_frames(scene_dir):
    if not scene_dir.is_dir(): return []
    return sorted(p for p in scene_dir.iterdir()
                  if p.is_file() and p.suffix.lower() in FRAME_EXT | VIDEO_EXT)

def check_material(base, final, sb, scenes=None):
    """返回 (ok, notes_text)。final=True 时任一硬伤 -> ok=False。"""
    problems, notes_all = [], ""
    for sid in (scenes or SCENE_IDS):
        d = base / sid
        frames = list_frames(d)
        notes = d / "notes.txt"
        nt = notes.read_text(encoding="utf-8", errors="ignore") if notes.exists() else ""
        notes_all += "\n" + nt
        if len(frames) < 4:
            problems.append(f"{sid}: 帧 {len(frames)} 个 (<4)，目录 {d}")
        if not notes.exists():
            problems.append(f"{sid}: 缺 notes.txt")
        elif re.search(r"TODO|待补|占位符|XXX", nt):
            problems.append(f"{sid}: notes.txt 含 TODO/待补/占位符，未定稿")
        for p in frames:
            if p.suffix.lower() in FRAME_EXT:
                try:
                    from PIL import Image
                    with Image.open(p) as im:
                        if im.width < 1280:
                            problems.append(f"{sid}/{p.name}: 宽 {im.width}px <1280，清晰度不足")
                except Exception as e:
                    problems.append(f"{sid}/{p.name}: 无法读取图片（{e}）")
        print(f"[{sid}] frames={len(frames)} notes={'有' if notes.exists() else '缺'} "
              f"files={[p.name for p in frames][:8]}")
    if final:
        for sid2, s2 in sb["scenes"].items():
            if not s2.get("credit") or "TODO" in s2.get("credit", ""):
                problems.append(f"{sid2}: 缺案例署名 credit（以 notes 作者信息为准）")
        if not sb.get("claimsVerified"):
            problems.append("storyboard.json claimsVerified=false：未逐条核对 notes.txt 前禁止正式出片")
        claims = sb["films"]["story"].get("claims", []) + \
                 [c for s in sb["scenes"].values() for c in s.get("claims", [])]
        for c in claims:
            missing = [t for t in c.get("tokens", []) if t not in notes_all]
            if missing:
                problems.append(f"声明与 notes 不一致：'{c['text']}' 缺 token {missing}")
    if problems:
        print("校验问题：")
        for p in problems: print(" -", p)
    else:
        print("校验通过" + ("（正式）" if final else "（自测）"))
    return (not problems) or not final, notes_all

# ---------------------------------------------------------------- 故事板展开
def film_beats(sb, film_id):
    film = sb["films"][film_id]
    if "beats" in film: return film["beats"]
    sid = film["sceneFilms"][0]; s = sb["scenes"][sid]
    return [{"scene": sid, "clock": s["clock"], "title": s["title"], "credit": s.get("credit", ""), "lines": s["lines"], "visuals": s.get("visuals", [])}]

# ---------------------------------------------------------------- TTS
def _wav_duration(p):
    with wave.open(str(p)) as w: return w.getnframes() / w.getframerate()

def _silence_wav(path, dur):
    with wave.open(str(path), "wb") as w:
        w.setnchannels(1); w.setsampwidth(2); w.setframerate(22050)
        w.writeframes(b"\x00\x00" * int(dur * 22050))

def espeak_cmd():
    p = os.environ.get("LW_ESPEAK_BIN") or shutil.which("espeak-ng")
    if p: return p, None
    iso = F / "tools/espeak/usr/bin/espeak-ng"
    if iso.exists():
        env = dict(os.environ)
        env["LD_LIBRARY_PATH"] = str(F / "tools/espeak/usr/lib/x86_64-linux-gnu")
        env["ESPEAK_DATA_PATH"] = str(F / "tools/espeak/usr/lib/x86_64-linux-gnu/espeak-ng-data")
        return str(iso), env
    return None, None

_tts_report = {}
_SPEAK_REPL = []  # storyboard ttsReplacements，如 [["GPU", "G P U"], ...]，仅作用于合成输入
_PIPER_VOICE = None

def tts_text(text):
    for a, b in _SPEAK_REPL:
        text = text.replace(a, b)
    return text

def _tts_sig():
    bits = []
    pm = Path(os.environ.get("LW_PIPER_MODEL", str(F / "tools/piper/zh_CN-chaowen-medium.onnx")))
    if pm.exists():
        bits.append("piper:" + hashlib.sha256(pm.read_bytes()).hexdigest()[:12])
        bits.append("ls=" + os.environ.get("LW_PIPER_LENGTH_SCALE", "1.05"))
    bits.append("espeak=" + os.environ.get("LW_TTS_VOICE", "zh") + "@" + os.environ.get("LW_TTS_SPEED", "165"))
    return hashlib.sha256("|".join(bits).encode()).hexdigest()[:10]

def tts_line(text, cache_dir):
    """返回 (时长秒, wav路径或None)。真实 TTS 失败则静默估时并记报告。"""
    spoken = tts_text(text)
    key = hashlib.sha256(spoken.encode()).hexdigest()[:16]
    override = Path(os.environ.get("LW_TTS_OVERRIDE_DIR", "")) / f"{key}.wav" \
        if os.environ.get("LW_TTS_OVERRIDE_DIR") else None
    if override and override.exists():
        _tts_report[text] = "override-wav"; return _wav_duration(override), override
    cache = cache_dir / f"{key}-{_tts_sig()}.wav"
    if cache.exists():
        return _wav_duration(cache), cache
    cache_dir.mkdir(parents=True, exist_ok=True)
    est = max(1.6, len(text) / 3.6)
    piper_model = os.environ.get("LW_PIPER_MODEL", str(F / "tools/piper/zh_CN-chaowen-medium.onnx"))
    if Path(piper_model).exists():
        try:  # 进程内合成：模型只加载一次（子进程逐行启动要反复加载 g2pW）
            global _PIPER_VOICE
            if _PIPER_VOICE is None:
                os.environ.setdefault("HF_HOME", str(F / "raw/hf-cache"))
                (F / "raw").mkdir(parents=True, exist_ok=True)
                os.chdir(F / "raw")  # g2pW 权重按相对路径下载，钉在 F/raw 而非仓库 cwd
                from piper.voice import PiperVoice
                _PIPER_VOICE = PiperVoice.load(piper_model)
            from piper.voice import SynthesisConfig
            import array as _arr
            cfg = SynthesisConfig(length_scale=float(os.environ.get("LW_PIPER_LENGTH_SCALE", "1.05")))
            sr, pcm = None, _arr.array("h")
            for ch in _PIPER_VOICE.synthesize(spoken, syn_config=cfg):
                sr = ch.sample_rate
                pcm.extend(int(max(-1.0, min(1.0, float(x))) * 32767) for x in ch.audio_float_array)
            if sr and len(pcm) > 1000:
                with wave.open(str(cache), "wb") as w:
                    w.setnchannels(1); w.setsampwidth(2); w.setframerate(sr); w.writeframes(pcm.tobytes())
                _tts_report[text] = "piper-chaowen(CC0)"; return _wav_duration(cache), cache
            print("piper 进程内合成为空（回退子进程）")
        except Exception as e:
            print(f"piper 进程内合成失败（回退子进程）: {e}")
        penv = dict(os.environ)
        penv.setdefault("HF_HOME", str(F / "raw/hf-cache"))  # g2pW 权重只落本地隔离缓存
        try:
            r = subprocess.run([sys.executable, "-m", "piper", "-m", piper_model,
                                "--length-scale", os.environ.get("LW_PIPER_LENGTH_SCALE", "1.05"),
                                "-f", str(cache)], input=spoken, capture_output=True, text=True,
                               timeout=300, env=penv)
            if r.returncode == 0 and cache.exists() and cache.stat().st_size > 1000:
                _tts_report[text] = "piper-chaowen(CC0)"; return _wav_duration(cache), cache
            print("piper 失败（回退）:", r.stderr[-500:])
        except Exception as e:
            print(f"piper 失败（回退）: {e}")
    exe, env = espeak_cmd()
    if exe:
        voice = os.environ.get("LW_TTS_VOICE", "zh")
        speed = os.environ.get("LW_TTS_SPEED", "165")
        r = subprocess.run([exe, "-v", voice, "-s", speed, "-w", str(cache), spoken],
                           capture_output=True, text=True, env=env, timeout=120)
        if r.returncode == 0 and cache.exists() and cache.stat().st_size > 1000:
            _tts_report[text] = f"espeak-ng({voice})"; return _wav_duration(cache), cache
        print("espeak 失败（回退静默）:", r.stderr[-500:])
    _tts_report[text] = "SILENT(无本地中文TTS,仅字幕)"
    _silence_wav(cache, est)
    return est, None  # None=静默，不把静音 wav 当旁白输入

# ---------------------------------------------------------------- 音乐（本地合成，无版权）
def make_music(path):
    if path.exists() and path.stat().st_size > 10000: return path
    import math, array
    sr, total = 22050, 32
    chords = [(110.0, 164.81, 220.0), (87.31, 130.81, 174.61),
              (98.0, 146.83, 196.0), (110.0, 164.81, 261.63)]  # Am F G C-ish
    samples = array.array("f", bytes(4 * sr * total))
    penta = [1.0, 9/8, 5/4, 3/2, 5/3, 2.0]
    for i in range(sr * total):
        t = i / sr
        ci = int(t // 8) % 4; blend = 1.0
        lt = t % 8
        if lt > 7.2: blend = (8 - lt) / 0.8
        def chord_val(c):
            return sum(0.34 * math.sin(2 * math.pi * f * t) for f in c) / 3
        v = chord_val(chords[ci])
        if blend < 1: v = v * blend + chord_val(chords[(ci + 1) % 4]) * (1 - blend)
        # 每秒一个五声音阶拨弦音（确定性伪随机）
        step = int(t); dt = t - step
        root = chords[ci][0] * 4 * penta[(step * 7 + ci * 3) % len(penta)]
        v += 0.10 * math.sin(2 * math.pi * root * t) * math.exp(-3.0 * dt)
        v *= 0.85 + 0.15 * math.sin(2 * math.pi * 0.25 * t)
        samples[i] = max(-1.0, min(1.0, v * 0.8))
    tail = sr * 2  # 尾部与头部交叉淡化，保证循环
    for i in range(tail):
        a = i / tail
        samples[sr * total - tail + i] *= (1 - a * 0.7)
    path.parent.mkdir(parents=True, exist_ok=True)
    with wave.open(str(path), "wb") as w:
        w.setnchannels(1); w.setsampwidth(2); w.setframerate(sr)
        w.writeframes(array.array("h", (int(s * 32767) for s in samples)).tobytes())
    return path

# ---------------------------------------------------------------- 画面合成
def gradient_bg(path, w=1920, h=1080, top=(6, 24, 44), bottom=(10, 60, 66)):
    from PIL import Image, ImageDraw
    im = Image.new("RGB", (w, h))
    for y in range(h):
        a = y / h
        c = tuple(int(top[i] + (bottom[i] - top[i]) * a) for i in range(3))
        ImageDraw.Draw(im).line([(0, y), (w, y)], fill=c)
    d = ImageDraw.Draw(im, "RGBA")
    for k in range(5):
        x = w * (0.72 - 0.06 * k); y = h * (0.18 + 0.07 * k)
        d.ellipse([x, y, x + 190, y + 190], outline=MINT + (60 - 8 * k,), width=5)
    im.save(path); return path

def make_overlay(path, W, H, *, kind, clock, title, caption, progress, disclaimer, sb, synth=False, credit=""):
    from PIL import Image, ImageDraw
    s = W / 1920.0
    im = Image.new("RGBA", (W, H), (0, 0, 0, 0))
    d = ImageDraw.Draw(im)
    panel_y0, panel_y1 = int(H - 300 * s), int(H - 64 * s)
    if kind in ("title", "closing"):
        d.rectangle([0, 0, W, H], fill=(4, 18, 36, 208 if kind == "title" else 218))
        if kind == "title":
            d.text((W // 2, int(H * 0.40)), "从课堂到科研", font=font(int(118 * s)),
                   fill=(255, 255, 255, 255), anchor="mm")
            d.rectangle([W // 2 - int(90 * s), int(H * 0.47), W // 2 + int(90 * s), int(H * 0.47) + int(8 * s)], fill=MINT + (255,))
            for j, ln in enumerate(wrap_px(d, caption, font(int(44 * s)), int(W * 0.7))[:2]):
                d.text((W // 2, int(H * 0.56) + j * int(62 * s)), ln, font=font(int(44 * s)),
                       fill=(220, 245, 240, 255), anchor="ma")
        else:
            d.text((W // 2, int(H * 0.30)), "22:00 · 成果保存", font=font(int(54 * s)),
                   fill=MINT + (255,), anchor="mm")
            for j, ln in enumerate(wrap_px(d, caption, font(int(40 * s)), int(W * 0.76))[:3]):
                d.text((W // 2, int(H * 0.38) + j * int(58 * s)), ln, font=font(int(40 * s)),
                       fill=(255, 255, 255, 255), anchor="ma")
            d.text((W // 2, int(H * 0.79)), sb.get("site", sb["portal"]), font=font(int(50 * s), mono=True),
                   fill=MINT + (255,), anchor="mm")
            d.text((W // 2, int(H * 0.87)), "控制台 " + sb["portal"], font=font(int(32 * s)),
                   fill=(220, 245, 240, 255), anchor="mm")
    else:
        d.rectangle([0, 0, W, H], fill=(4, 18, 36, 70))
        chip = f"{clock} · {title}" if clock else title
        cf = font(int(34 * s))
        tw = d.textlength(chip, font=cf)
        x0, y0 = int(44 * s), int(36 * s)
        d.rounded_rectangle([x0, y0, x0 + tw + int(56 * s), y0 + int(64 * s)], radius=int(32 * s), fill=MINT + (255,))
        d.text((x0 + int(28 * s), y0 + int(32 * s)), chip, font=cf, fill=INK + (255,), anchor="lm")
        d.text((W - int(48 * s), y0 + int(32 * s)), credit or "LABWEAVER", font=font(int(30 * s)),
               fill=(255, 255, 255, 190), anchor="rm")
        mx = int(44 * s); pw = W - 2 * mx
        d.rounded_rectangle([mx, panel_y0, mx + pw, panel_y1], radius=int(26 * s), fill=INK + (242,))
        d.rectangle([mx, panel_y0 + int(18 * s), mx + int(10 * s), panel_y1 - int(18 * s)], fill=MINT + (255,))
        lines = wrap_px(d, caption, font(int(46 * s)), pw - int(110 * s))[:2]
        for j, ln in enumerate(lines):
            d.text((mx + int(52 * s), panel_y0 + int(46 * s) + j * int(64 * s)), ln,
                   font=font(int(46 * s)), fill=(255, 255, 255, 255), anchor="la")
        d.text((mx + pw - int(30 * s), panel_y1 - int(24 * s)), disclaimer,
               font=font(int(25 * s)), fill=MINT + (230,), anchor="rb")
    if kind not in ("title", "closing"):
        pass
    else:
        d.text((W // 2, H - int(36 * s)), disclaimer, font=font(int(27 * s)),
               fill=MINT + (230,), anchor="mb")
    # 进度条
    d.rectangle([0, H - int(8 * s), W, H], fill=(255, 255, 255, 70))
    d.rectangle([0, H - int(8 * s), max(1, int(W * progress)), H], fill=MINT + (255,))
    if synth:
        d.rectangle([0, 0, W, int(46 * s)], fill=(200, 40, 40, 220))
        d.text((W // 2, int(23 * s)), "SELFTEST SYNTHETIC · 合成自测画面", font=font(int(28 * s)),
               fill=(255, 255, 255, 255), anchor="mm")
    im.save(path); return path

def synthetic_frames(base):
    from PIL import Image, ImageDraw
    base.mkdir(parents=True, exist_ok=True)
    palettes = {"classroom": (20, 70, 110), "xv6": (30, 50, 90), "network": (10, 80, 90),
                "gpu": (50, 40, 100), "ai": (15, 90, 80)}
    sb = load_storyboard()
    for sid, top in palettes.items():
        d = base / sid; d.mkdir(parents=True, exist_ok=True)
        for i in range(6):
            p = d / f"{i+1:02d}.png"
            if p.exists(): continue
            gradient_bg(p, 1280, 720, top=(6, 24, 44), bottom=top)
            im = Image.open(p).convert("RGB"); dr = ImageDraw.Draw(im, "RGBA")
            cx, cy = 300 + i * 120, 200 + (i % 3) * 60
            dr.ellipse([cx, cy, cx + 220, cy + 220], outline=MINT + (255,), width=8)
            dr.rectangle([80, 520, 1200, 528], fill=(255, 255, 255, 120))
            dr.rectangle([80, 520, 80 + i * 180, 528], fill=MINT + (255,))
            dr.text((640, 300), sid.upper(), font=font(110), fill=(255, 255, 255, 255), anchor="mm")
            dr.text((640, 380), f"{sb['scenes'][sid]['clock']} frame {i+1}", font=font(44), fill=MINT + (255,), anchor="mm")
            dr.rectangle([0, 0, 1280, 52], fill=(200, 40, 40, 255))
            dr.text((640, 26), "SELFTEST SYNTHETIC · 非真实素材", font=font(34), fill=(255, 255, 255, 255), anchor="mm")
            im.save(p)
        (d / "notes.txt").write_text("SELFTEST synthetic fixture, not real material.\n", encoding="utf-8")

# ---------------------------------------------------------------- 渲染
def fmt_vtt(t):
    h = int(t // 3600); m = int(t % 3600 // 60); s = int(t % 60); ms = int((t - int(t)) * 1000)
    return f"{h:02d}:{m:02d}:{s:02d}.{ms:03d}"

def _poster_resolve(base, sid, spec_name, tag):
    from PIL import Image
    cand = base / sid / spec_name if spec_name else None
    if cand and cand.exists() and cand.suffix.lower() in FRAME_EXT: return cand
    fr = list_frames(base / sid)
    stills = [p for p in fr if p.suffix.lower() in FRAME_EXT]
    if stills: return stills[0]
    vids = [p for p in fr if p.suffix.lower() in VIDEO_EXT]
    if vids:
        ff = ffmpeg_exe(); out = RAW / f"poster-src-{tag}.jpg"
        run([ff, "-y", "-ss", f"{probe_duration(ff, vids[0]) * 0.5:.2f}", "-i", str(vids[0]),
             "-frames:v", "1", "-q:v", "2", str(out)])
        if out.exists(): return out
    bg = RAW / f"poster-src-{tag}.png"; return gradient_bg(bg)

def _cover(im, w, h, focus=(0.5, 0.5)):
    scale = max(w / im.width, h / im.height)
    im = im.resize((round(im.width * scale), round(im.height * scale)))
    x = min(max(0, int(focus[0] * im.width - w / 2)), im.width - w)
    y = min(max(0, int(focus[1] * im.height - h / 2)), im.height - h)
    return im.crop((x, y, x + w, y + h))

def make_poster(sb, film_id, base, out, synth=False):
    """独立原创杂志式封面：墨蓝/薄荷，大标题置上部（避开播放器中央按钮），真实结果图裁切为主视觉。"""
    from PIL import Image, ImageDraw
    W, H = 1920, 1080
    bg = RAW / f"poster-bg-{film_id}.png"; gradient_bg(bg, W, H)
    im = Image.open(bg).convert("RGB"); d = ImageDraw.Draw(im, "RGBA")
    disclaimer = sb["disclaimerSelftest"] if synth else sb["disclaimerFinal"]
    site = sb.get("site", sb["portal"])
    if film_id == "story":
        eyebrow, title, subtitle = "主片 · 从课堂到科研", "从课堂到科研", "打开浏览器，实验就能开始"
        title_size = 150
    else:
        sc = sb["scenes"][film_id]; spec = sc.get("poster", {})
        eyebrow, title, subtitle = f"{sc['clock']} · {sc['title']}", spec.get("title", sc["title"]), spec.get("subtitle", "")
        title_size = 104
    d.text((80, 58), "L A B W E A V E R", font=font(34, mono=True), fill=MINT + (255,))
    d.text((W - 80, 66), eyebrow, font=font(34), fill=(220, 245, 240, 255), anchor="ra")
    d.rectangle([80, 122, W - 80, 128], fill=MINT + (255,))
    ty = 168
    for ln in wrap_px(d, title, font(title_size), W - 160)[:2]:
        d.text((80, ty), ln, font=font(title_size), fill=(255, 255, 255, 255)); ty += title_size + 16
    if subtitle:
        for ln in wrap_px(d, subtitle, font(42), W - 160)[:2]:
            d.text((80, ty + 6), ln, font=font(42), fill=MINT + (255,)); ty += 56
    if film_id == "story":
        tw, gap, th, ty0 = 332, 24, 300, 580
        for k, sid in enumerate(SCENE_IDS):
            src = _poster_resolve(base, sid, sb["scenes"][sid].get("poster", {}).get("src"), sid)
            thumb = _cover(Image.open(src).convert("RGB"), tw, th, sb["scenes"][sid].get("poster", {}).get("focus", (0.5, 0.5)))
            x0 = 80 + k * (tw + gap)
            d.rectangle([x0 - 8, ty0 - 8, x0 + tw + 8, ty0 + th + 8], outline=MINT + (255,), width=5)
            im.paste(thumb, (x0, ty0))
        d.text((80, 940), site, font=font(52, mono=True), fill=(255, 255, 255, 255))
        d.text((W - 80, 952), disclaimer, font=font(27), fill=MINT + (255,), anchor="ra")
    else:
        ghost = f"{SCENE_IDS.index(film_id) + 1:02d}"
        d.text((W - 70, 130), ghost, font=font(380), fill=(18, 74, 92, 255), anchor="ra")
        src = _poster_resolve(base, film_id, sb["scenes"][film_id].get("poster", {}).get("src"), film_id)
        rect = (80, 430, 1760, 540)
        d.rectangle([rect[0] - 10, rect[1] - 10, rect[0] + rect[2] + 10, rect[1] + rect[3] + 10], outline=MINT + (255,), width=6)
        im.paste(_cover(Image.open(src).convert("RGB"), rect[2], rect[3], sb["scenes"][film_id].get("poster", {}).get("focus", (0.5, 0.5))), (rect[0], rect[1]))
        d.text((80, 1006), disclaimer, font=font(27), fill=MINT + (255,))
        d.text((W - 80, 1006), site, font=font(34, mono=True), fill=(255, 255, 255, 255), anchor="ra")
    if synth:
        d.rectangle([0, 0, W, 46], fill=(200, 40, 40, 255))
        d.text((W // 2, 23), "SELFTEST SYNTHETIC · 合成自测画面", font=font(28), fill=(255, 255, 255, 255), anchor="mm")
    out.parent.mkdir(parents=True, exist_ok=True)
    im.save(out, quality=90)
    print(f"poster {out}")
    return out

def build_segments(sb, film_id, frames_map, work, cfg):
    beats = film_beats(sb, film_id)
    counters, segs, total_est = {}, [], 0.0
    bg = gradient_bg(work / f"{film_id}-bg.png")
    # 先算总时长（TTS 在此生成/命中缓存）
    raw = []
    for beat in beats:
        for li, line in enumerate(beat["lines"]):
            dur, wav = tts_line(line, RAW / "tts-cache")
            raw.append((beat, li, line, dur, wav))
    total_natural = sum(d + 0.5 for _, _, _, d, _ in raw)
    print(f"[{film_id}] 旁白自然时长合计 {total_natural:.1f}s（scale={cfg['scale']}）")
    t = 0.0
    for beat, li, line, ndur, wav in raw:
        kind = beat.get("kind", "scene")
        visuals = beat.get("visuals") or []
        spec = visuals[li] if li < len(visuals) else None
        vstart, crop, credit_scene = 0.0, None, beat.get("scene")
        if spec:
            credit_scene = spec.get("scene") or credit_scene
            img = (cfg.get("base") or SAFE) / credit_scene / spec["src"]
            vstart = float(spec.get("start", 0.0)); crop = spec.get("crop")
            if kind == "closing": kind = "scene"  # 结尾真实数据图走常规字幕条，仅末行留品牌卡
        elif kind == "title": img = frames_map["classroom"][0]
        elif kind == "closing": img = bg
        else:
            sid = beat["scene"]; fr = frames_map[sid]
            idx = counters.get(sid, 0); counters[sid] = idx + 1
            img = fr[idx % len(fr)]
        dur = (ndur + 0.5) * cfg["scale"]
        dur = max(dur, 1.2 if cfg["scale"] < 1 else 2.2)
        segs.append(dict(img=img, dur=dur, start=t, clock=beat.get("clock", ""),
                         title=beat.get("title", sb["title"]), caption=line,
                         credit=beat.get("credit") or (sb["scenes"][credit_scene].get("credit", "") if credit_scene else ""),
                         kind=kind, wav=wav, vstart=vstart, crop=crop))
        t += dur
    return segs, t

def render_film(sb, film_id, frames_map, out_dir, cfg):
    out_dir.mkdir(parents=True, exist_ok=True)
    work = RAW / f"work-{film_id}-{'selftest' if cfg['synth'] else 'final'}"
    work.mkdir(parents=True, exist_ok=True)
    segs, total = build_segments(sb, film_id, frames_map, work, cfg)
    W, H, fps = cfg["w"], cfg["h"], cfg["fps"]
    disclaimer = sb["disclaimerSelftest"] if cfg["synth"] else sb["disclaimerFinal"]
    ff = ffmpeg_exe()
    cmd, filters, vlabels = [ff, "-y"], [], []
    audio_inputs = []  # (input_index, start_sec)
    next_in = 0
    for i, s in enumerate(segs):
        img_in, ov_in = next_in, next_in + 1; next_in += 2
        path = str(s["img"])
        if s["img"].suffix.lower() in VIDEO_EXT:
            cmd += ["-i", path]  # 真实录屏只播一次不循环；窗口不足时冻结尾帧补齐段长
            start = float(s.get("vstart", 0.0))
            base = (f"[{img_in}:v]trim={start:.3f}:{start + s['dur']:.3f},setpts=PTS-STARTPTS,"
                    f"scale={W}:{H}:force_original_aspect_ratio=decrease,pad={W}:{H}:(ow-iw)/2:(oh-ih)/2:color=0x081020,"
                    f"tpad=stop_mode=clone:stop_duration={s['dur']:.3f},trim=0:{s['dur']:.3f},setpts=PTS-STARTPTS,fps={fps}")
        else:
            cmd += ["-i", path]
            frames_n = max(2, int(s["dur"] * fps))
            mode = i % 3
            # contain+垫底而非 cover 裁切：4:3 素材页眉不被吃掉；小幅居中缩放保持动态
            if mode == 0: z = f"1+0.05*on/{frames_n}"
            elif mode == 1: z = f"1.05-0.05*on/{frames_n}"
            else: z = f"1.02+0.03*on/{frames_n}"
            cropf = ""
            if s.get("crop"):
                cx0, cy0, cx1, cy1 = s["crop"]
                cropf = f"crop='iw*{cx1-cx0:.4f}':'ih*{cy1-cy0:.4f}':'iw*{cx0:.4f}':'ih*{cy0:.4f}',"
            base = (f"[{img_in}:v]{cropf}scale={W*2}:{H*2}:force_original_aspect_ratio=decrease,"
                    f"pad={W*2}:{H*2}:(ow-iw)/2:(oh-ih)/2:color=0x081020,"
                    f"zoompan=z='{z}':x='iw/2-(iw/zoom/2)':y='ih/2-(ih/zoom/2)':d={frames_n}:s={W}x{H}:fps={fps}")
        ov = work / f"ov-{film_id}-{i:02d}.png"
        make_overlay(ov, W, H, kind=s["kind"], clock=s["clock"], title=s["title"],
                     caption=s["caption"], progress=(s["start"] + s["dur"] / 2) / total,
                     disclaimer=disclaimer, sb=sb, synth=cfg["synth"], credit=s.get("credit", ""))
        cmd += ["-loop", "1", "-framerate", str(fps), "-t", f"{s['dur']:.3f}", "-i", str(ov)]
        fd = min(0.4, s["dur"] * 0.2)
        filters.append(base + f"[zb{i}];[zb{i}][{ov_in}:v]overlay=0:0,fade=t=in:st=0:d={fd:.3f},"
                              f"fade=t=out:st={max(0, s['dur']-fd):.3f}:d={fd:.3f},setsar=1,format=yuv420p[v{i}]")
        vlabels.append(f"[v{i}]")
    music_in = next_in; next_in += 1
    music = make_music(RAW / "music-loop.wav")
    cmd += ["-stream_loop", "-1", "-i", str(music)]
    afilters, alabels = [f"[{music_in}:a]volume=0.16,aresample=44100,atrim=0:{total:.3f},asetpts=N/SR/TB[mus]"], ["[mus]"]
    for i, s in enumerate(segs):
        if s["wav"] is None: continue
        ii = next_in; next_in += 1
        cmd += ["-i", str(s["wav"])]
        ms = int(s["start"] * 1000)
        afilters.append(f"[{ii}:a]aresample=44100,adelay={ms}|{ms},apad,atrim=0:{total:.3f},asetpts=N/SR/TB[na{i}]")
        alabels.append(f"[na{i}]")
    filters += afilters
    if len(alabels) > 1:
        filters.append("".join(alabels) + f"amix=inputs={len(alabels)}:normalize=0:duration=longest,atrim=0:{total:.3f},"
                       f"alimiter=limit=0.85:level=0,afade=t=out:st={max(0,total-2):.3f}:d=2[aout]")
    else:
        filters.append(f"[mus]afade=t=out:st={max(0,total-2):.3f}:d=2[aout]")
    filters.append("".join(vlabels) + f"concat=n={len(segs)}:v=1:a=0[vout]")
    out_mp4 = out_dir / f"{film_id}.mp4"
    cmd += ["-filter_complex", ";".join(filters),
            "-map", "[vout]", "-map", "[aout]",
            "-c:v", "libx264", "-preset", cfg["preset"], "-crf", str(cfg["crf"]),
            "-pix_fmt", "yuv420p", "-tag:v", "avc1", "-r", str(fps),
            "-c:a", "aac", "-b:a", "128k", "-ac", "2",
            "-movflags", "+faststart", "-t", f"{total:.3f}", str(out_mp4)]
    run(cmd)
    # poster + vtt
    make_poster(sb, film_id, cfg.get("base") or SAFE, out_dir / f"{film_id}.jpg", synth=cfg["synth"])
    vtt_note = sb["disclaimerSelftest"] if cfg["synth"] else sb.get("vttNoteFinal", disclaimer)
    vtt = ["WEBVTT", "", f"NOTE {vtt_note}", ""]
    for s in segs:
        vtt += [f"{fmt_vtt(s['start'])} --> {fmt_vtt(s['start']+s['dur'])}", s["caption"], ""]
    (out_dir / f"{film_id}.vtt").write_text("\n".join(vtt), encoding="utf-8")
    if cfg["scale"] == 1.0:
        lo, hi = (130, 175) if film_id == "story" else (28, 65)
        if not (lo <= total <= hi):
            print(f"警告：{film_id} 正式时长 {total:.1f}s 不在 {'130–175' if film_id=='story' else '30–60'}s 目标区，"
                  "请调整 storyboard 旁白或 LW_TTS_SPEED 后重渲")
    info = probe(ff, out_mp4)
    print(f"[{film_id}] expected={total:.2f}s probe={info} -> {out_mp4}")
    if "h264" not in info: raise SystemExit(f"{film_id}: 输出非 H264: {info}")
    m = re.search(r"Duration: (\d+):(\d+):([\d.]+)", info)
    if m:
        got = int(m.group(1)) * 3600 + int(m.group(2)) * 60 + float(m.group(3))
        if abs(got - total) > max(2.0, total * 0.12):
            raise SystemExit(f"{film_id}: 时长偏差 expected={total:.2f} got={got:.2f}")
    return out_mp4

_VDUR = {}
def probe_duration(ff, path):
    if str(path) not in _VDUR:
        m = re.search(r"Duration: (\d+):(\d+):([\d.]+)", probe(ff, path))
        _VDUR[str(path)] = (int(m.group(1)) * 3600 + int(m.group(2)) * 60 + float(m.group(3))) if m else 0.0
    return _VDUR[str(path)]

def probe(ff, path):
    r = subprocess.run([ff, "-i", str(path)], capture_output=True, text=True)
    return r.stderr

# ---------------------------------------------------------------- PPTX
def build_pptx(sb, frames_map, out, synth):
    from pptx import Presentation
    from pptx.util import Inches, Pt, Emu
    from pptx.dml.color import RGBColor
    from pptx.enum.text import PP_ALIGN
    prs = Presentation(); prs.slide_width = Inches(13.333); prs.slide_height = Inches(7.5)
    blank = prs.slide_layouts[6]
    INK_C, MINT_C, WHITE_C = RGBColor(8, 32, 57), RGBColor(94, 234, 212), RGBColor(255, 255, 255)
    def slide(title, sub="", notes=""):
        sl = prs.slides.add_slide(blank)
        bg = sl.shapes.add_shape(1, 0, 0, prs.slide_width, prs.slide_height)
        bg.fill.solid(); bg.fill.fore_color.rgb = INK_C; bg.line.fill.background()
        bar = sl.shapes.add_shape(1, Inches(0.6), Inches(0.45), Inches(0.12), Inches(0.62))
        bar.fill.solid(); bar.fill.fore_color.rgb = MINT_C; bar.line.fill.background()
        tx = sl.shapes.add_textbox(Inches(0.9), Inches(0.4), Inches(11.5), Inches(0.8))
        tf = tx.text_frame; tf.word_wrap = True
        p = tf.paragraphs[0]; p.text = title; p.font.size = Pt(38); p.font.bold = True; p.font.color.rgb = WHITE_C
        if sub:
            p2 = tf.add_paragraph(); p2.text = sub; p2.font.size = Pt(20); p2.font.color.rgb = MINT_C
        foot = sl.shapes.add_textbox(Inches(0.6), Inches(6.95), Inches(12), Inches(0.4))
        fp = foot.text_frame.paragraphs[0]
        fp.text = ("自测样例 · 合成画面，非真实素材" if synth else
                   "演示账号 · 传感器数据为合成 · 结果来自实测")
        fp.font.size = Pt(13); fp.font.color.rgb = MINT_C
        if notes: sl.notes_slide.placeholders[1].text = notes
        return sl
    def bullets(sl, items, x=0.7, y=1.6, w=6.2, h=4.8, size=21):
        tx = sl.shapes.add_textbox(Inches(x), Inches(y), Inches(w), Inches(h))
        tf = tx.text_frame; tf.word_wrap = True
        for i, it in enumerate(items):
            p = tf.paragraphs[0] if i == 0 else tf.add_paragraph()
            p.text = it; p.font.size = Pt(size); p.font.color.rgb = WHITE_C; p.space_after = Pt(14)
    def pic(sl, path, x, y, w, h):
        """完整 contain：不裁左右、不拉伸，居中留白（页眉与文字不被切）。"""
        if path and Path(path).suffix.lower() in FRAME_EXT:
            from PIL import Image as _Im
            iw, ih = _Im.open(path).size
            k = min(w / iw, h / ih)
            pw, ph = iw * k, ih * k
            sl.shapes.add_picture(str(path), Inches(x + (w - pw) / 2), Inches(y + (h - ph) / 2),
                                  Inches(pw), Inches(ph))
    def stills_of(frames, tag, prefer=None):
        """PPTX 配图：优先海报指定的真实结果图；无静帧时抽录屏 60% 处代表帧。"""
        stills = [p for p in frames if p.suffix.lower() in FRAME_EXT]
        if stills:
            if prefer:
                stills.sort(key=lambda p: 0 if p.name == prefer else 1)
            return stills
        vids = [p for p in frames if p.suffix.lower() in VIDEO_EXT]
        if not vids: return []
        src = vids[0]; out = RAW / f"pptx-still-{tag}.jpg"
        ff = ffmpeg_exe(); at = probe_duration(ff, src) * 0.6
        run([ff, "-y", "-ss", f"{at:.2f}", "-i", str(src), "-frames:v", "1", "-q:v", "2", str(out)])
        return [out] if out.exists() else []
    # 1 封面
    sl = slide("从课堂到科研", "打开浏览器，实验就能开始。课堂、代码、系统、网络、算力与 AI，一条线走完。",
               notes="打开浏览器，实验就能开始。")
    _cs = stills_of(frames_map["classroom"], "cover")
    pic(sl, (_cs[1] if len(_cs) > 1 else _cs[0]) if _cs else None, 0.6, 2.5, 12.1, 4.0)
    # 2 时间线
    beats = sb["films"]["story"]["beats"]
    sl = slide("一天的故事", "从早到晚，一条时钟线走完全天",
               notes="按一天时钟推进：课堂、代码、xv6、网络、GPU、AI、成果保存。")
    bullets(sl, [f"{b.get('clock','')}  {b.get('title','')}" for b in beats if b.get("clock")], y=2.0, size=24)
    # 3-7 场景
    for sid in SCENE_IDS:
        s = sb["scenes"][sid]
        sl = slide(s["title"], s["clock"], notes="\n".join(s["lines"]))
        bullets(sl, s["lines"], size=18)
        _ss = stills_of(frames_map[sid], sid, prefer=s.get("poster", {}).get("src"))
        pic(sl, _ss[0] if _ss else None, 7.2, 1.6, 5.4, 3.4)
        for c in s.get("claims", []):
            tx = sl.shapes.add_textbox(Inches(7.2), Inches(5.3), Inches(5.4), Inches(1.2))
            tf = tx.text_frame; tf.word_wrap = True
            p = tf.paragraphs[0]; p.text = "实测口径：" + c["text"]; p.font.size = Pt(17); p.font.color.rgb = MINT_C
    # 8 规模实测
    sl = slide("规模实测：说清数字", "100 个独立账号全部就绪，同一时刻最多 43 个在运行、57 个排队等待。",
               notes="100 个独立账号全部就绪；峰值 43 个运行、57 个排队。不是 100 人同时运行，57 个排队等候，轮到即运行。")
    bullets(sl, ["100 —— 独立账号全部就绪", "43 —— 同一时刻最多在运行", "57 —— 排队等待",
                 "不是 100 人同时运行；57 个排队等候，轮到即运行。"], size=26)
    # 9 入口
    sl = slide("从第一课，到第一次科研", f"公开官网：{sb.get('site', sb['portal'])}",
               notes="欢迎在官网入口体验。演示账号 · 传感器数据为合成 · 手写数字来自公开数据集，真实结果以页面和记录为准。")
    bullets(sl, ["课堂入课、代码运行、系统与网络实验、GPU、AI 工作区，都在浏览器里完成。",
                 "成果保存下来，记录和文件都在。", f"官网：{sb.get('site', sb['portal'])}（控制台为 portal 子域）"], size=23)
    # 10 反馈
    sl = slide("欢迎反馈（不自动上传）", "通过官网“反馈体验”入口提交，不自动上传。",
               notes="通过官网“反馈体验”入口提交；不写密钥与私密信息。")
    bullets(sl, ["说清：场景、任务、步骤、实际与期望、影响、改进建议。", "区分本人原话与转述。",
                 "不要粘贴密钥、令牌、内网地址和可识别身份。"], size=22)
    out.parent.mkdir(parents=True, exist_ok=True)
    prs.save(str(out))
    print(f"PPTX {out} slides={len(prs.slides._sldIdLst)}")
    return out

# ---------------------------------------------------------------- 主流程
def frames_map(base, sb=None):
    """场景 preferVideo 且有真实录屏时整段用动态帧；否则按故事序用静帧/录屏混排。"""
    out = {}
    for sid in SCENE_IDS:
        fr = list_frames(base / sid)
        vids = [p for p in fr if p.suffix.lower() in VIDEO_EXT]
        pv = (sb or {}).get("scenes", {}).get(sid, {}).get("preferVideo")
        out[sid] = vids if (pv and vids) else fr
    return out

def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest="cmd", required=True)
    c = sub.add_parser("check"); c.add_argument("--final", action="store_true")
    c.add_argument("--base", default=None, help="素材根目录（selftest 时指向 fixtures）")
    r = sub.add_parser("render"); r.add_argument("--only", default=None); r.add_argument("--out-dir", default=None)
    r.add_argument("--selftest", action="store_true")
    p = sub.add_parser("pptx"); p.add_argument("--selftest", action="store_true"); p.add_argument("--final", action="store_true")
    args = ap.parse_args()
    sb = load_storyboard()
    _SPEAK_REPL[:] = sb.get("ttsReplacements", [])

    if args.cmd == "check":
        base = Path(args.base) if args.base else SAFE
        ok, _ = check_material(base, args.final, sb)
        return 0 if ok else 1

    if args.cmd == "pptx":
        if args.selftest == args.final:
            ap.error("pptx 必须二选一：--selftest 或 --final")
        if args.final:
            ok, _ = check_material(SAFE, True, sb)
            if not ok: raise SystemExit("正式 PPTX 被拒绝：素材/声明未满足")
            fm, out = {sid: list_frames(SAFE / sid) for sid in SCENE_IDS}, FINAL / "LabWeaver.pptx"
        else:
            fx = RAW / "selftest-fixtures"; synthetic_frames(fx)
            fm, out = {sid: list_frames(fx / sid) for sid in SCENE_IDS}, RAW / "selftest" / "LabWeaver.pptx"
            if any(not fm[s] for s in SCENE_IDS): raise SystemExit("合成帧生成失败")
        build_pptx(sb, fm, out, synth=args.selftest)
        return 0

    if args.cmd == "render":
        only = [x for x in args.only.split(",") if x] if args.only else FILM_IDS
        unknown = [x for x in only if x not in FILM_IDS]
        if unknown: raise SystemExit(f"未知影片 {unknown}，可选 {FILM_IDS}")
        if args.selftest:
            fx = RAW / "selftest-fixtures"; synthetic_frames(fx)
            check_material(fx, False, sb)
            cfg = dict(w=640, h=360, fps=15, scale=0.15, preset="veryfast", crf=28, synth=True, base=fx)
            out_dir, fm = RAW / "selftest", frames_map(fx, sb)
        else:
            ok, _ = check_material(SAFE, True, sb)
            if not ok: raise SystemExit("正式渲染被拒绝：素材/声明未满足（见上）。先补 safe 素材并核对 notes 后再跑")
            cfg = dict(w=1920, h=1080, fps=30, scale=1.0, preset="medium", crf=18, synth=False, base=SAFE)
            out_dir, fm = (Path(args.out_dir) if args.out_dir else FINAL), frames_map(SAFE, sb)
        for fid in only:
            if fid != "story" and not fm[fid]: raise SystemExit(f"{fid} 无帧")
            render_film(sb, fid, fm, out_dir, cfg)
        engines = {}
        for v in _tts_report.values(): engines[v] = engines.get(v, 0) + 1
        print("TTS 引擎统计:", engines)
        print("完成 ->", out_dir)
    return 0

if __name__ == "__main__":
    sys.exit(main())
