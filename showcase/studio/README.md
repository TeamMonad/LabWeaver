# LabWeaver 宣传片渲染工程（showcase/studio）

《从课堂到科研》约 150 秒主片 + 五个 30–60 秒分场短片 + 中文 PPTX。
墨蓝/薄荷，16:9，场景化 Ken Burns（缩放/平移）+ 交叉淡入淡出 + 旁白/字幕同源，
不是静态字卡堆叠。主片时钟线：08:30 课堂、09:00 代码、10:30 xv6、14:00 网络、
16:00 GPU、20:00 AI、22:00 成果保存。

## 输入（素材方提供，缺一不正式出片）

`/var/tmp/lw-film/safe/<classroom|xv6|network|gpu,ai>/`：`01.png…`（或真实录屏 `.mp4`，
每场顺序 ≥4 帧）+ `notes.txt`（逐帧含义、真实结果、出处(非敏感)、复现说明）。
身份、密钥、内网地址、UUID、路径须在入 safe 前裁掉或不可逆脱敏。

文案与声明在 `storyboard.json`：`claims[].tokens` 必须在 notes 中出现，
且人工逐条核对真实结果后把 `claimsVerified` 改为 `true`，正式模式才放行。
规模口径：100 个独立账号全部就绪、峰值 43 个在运行、57 个排队——非百人同跑。

## 环境（隔离，不装全局）

```sh
python3 -m venv /var/tmp/lw-film/.venv
/var/tmp/lw-film/.venv/bin/pip install -r showcase/studio/requirements.txt
# 本地神经中文 TTS（唯一正式配音路径，许可见 TTS_LICENSES.md）：
#  Piper 超文 zh_CN-chaowen-medium（数据集 CC0），模型放
#  /var/tmp/lw-film/tools/piper/（render.py 默认识别该路径）；requirements 含 piper-tts[zh]。
#  兜底 espeak-ng（隔离解压在 F/tools/espeak）、预置 wav 覆盖（LW_TTS_OVERRIDE_DIR，
#  文件名 sha256(替换后文本)[:16].wav）仅供管线自测，正式配音不得用兜底冒充。
# 环境变量：LW_FILM_ROOT（默认 /var/tmp/lw-film）、LW_PIPER_MODEL、LW_PIPER_LENGTH_SCALE
```

背景音乐为本工程本地合成的和声垫（`make_music`，无版权素材）。

## 脚本原则与动态帧

- 每段按“真实问题 → 操作 → 具体可见结果”（如 hello 逐字对上、测试 355/359、路由核验 100/100）
  写，不朗读功能清单；不用无证据的绝对说法。结论以 notes 为准，
  `claimsVerified` 未核验前正式模式拒绝出片。
- 五案例在画面右上署名（storyboard `credit`，现为角色署名，notes 到位后换作者实名）。
- 术语读音只影响 TTS 合成输入（`ttsReplacements`）：GPU→G P U、xv6→X V 六、pi→派、
  ping→拼、vector_add→vector add、C++→C 加加；字幕保持原术语。
- 摄制者有真实录屏 `.mp4` 时整段用动态录屏（按使用次数在录屏内偏移取段，不重复截一帧）；
  只有静帧时才用顺序静帧 + Ken Burns。

## 命令

```sh
cd <你的工作树根>    # 路径按实际改
PY=/var/tmp/lw-film/.venv/bin/python
$PY showcase/studio/render.py check --final          # 素材/声明校验（正式放行门）
$PY showcase/studio/render.py render --selftest      # 合成抽象帧自测 -> /var/tmp/lw-film/raw/selftest/
$PY showcase/studio/render.py pptx --selftest        # 自测 PPTX -> raw/selftest/LabWeaver.pptx
$PY showcase/studio/render.py render                 # 正式：F/final/{story,classroom,xv6,network,gpu,ai}.{mp4,jpg,vtt}
$PY showcase/studio/render.py pptx --final           # 正式：F/final/LabWeaver.pptx
$PY showcase/studio/render.py render --only classroom
```

`F/final/*.zip` 由各实验作者制作，本工程从不生成、覆盖或删除任何 zip；
本工程只写 `final/{story,classroom,xv6,network,gpu,ai}.{mp4,jpg,vtt}` 与 `final/LabWeaver.pptx`。

公开官网：labweaver.2018wzh.top（控制台为 portal 子域 portal.labweaver.2018wzh.top）。
口径：演示账号 · 传感器数据为合成 · 手写数字来自公开数据集，片头/片尾与字幕条明示。海报为本工程原创杂志式封面
（墨蓝/薄荷、大标题避开播放器中央按钮、真实结果图为主视觉），不再截视频帧。

## 反馈（同步收集）

制作者在 `/var/tmp/lw-film/FilmStudio-feedback.md` 记录制作体验（观察与用户原话分开）。
观众反馈用 `feedback-template.md`：本地复制填写，经官网现有反馈渠道提交，不自动上传。

## 实测（Piper 超文，length_scale=1.05；正式片 1920×1080）

主片 146.2s；短片 classroom 57.3s、xv6 41.2s、network 37.3s、gpu 45.3s、ai 53.7s；
全部 H264/AAC，限幅后峰值 -1.0dB。GPU/AI 段源为整段真实录屏（preferVideo）。
换语速（LW_PIPER_LENGTH_SCALE）时长会变，正式渲染会按目标区告警（主片 130–175s、短片 30–60s）。
QA 抽帧结论（raw/qa）：署名、章节牌、字幕条无裁字；contain 垫底不吃素材页眉；
残留：左上章节牌会遮素材装饰页眉左侧一角（教学内容完整），底部字幕条会遮录屏底部数行。
PPTX：10 页，场景页配图含录屏抽帧（60% 处）；本机无 LibreOffice，未做可视渲染验收，
请在 PowerPoint/WPS 打开复核版式后再发布。

## 当前状态（以每次 check 输出为准）

素材未就绪时 `check --final` / `render` / `pptx --final` 会拒绝正式出片；
`selftest` 只用明确标红的合成抽象帧验证管线（H264/时长/字幕/海报/PPTX），
产物在 raw/selftest，不冒充真实成品、不进 final。
