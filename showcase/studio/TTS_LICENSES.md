# 本地中文 TTS 选型与许可记录

要求：合法可商用、本地运行、不克隆声音、不上传素材。正式配音优先顺序如下，
render.py 按此顺序自动选用；实际使用哪种会在渲染日志的 TTS 引擎统计中打印。

## 首选：Piper 超文 zh_CN-chaowen-medium（CC0 数据集）

- 引擎：`piper-tts` 1.9.2（OHF-Voice/piper1-gpl；PyPI 元数据 License: GPL-3.0-or-later）。
  仅本地运行合成，不分发引擎代码本身。
- 声学模型：`zh_CN-chaowen-medium.onnx`，源
  https://huggingface.co/rhasspy/piper-voices/tree/main/zh/zh_CN/chaowen/medium
  本地路径 `/var/tmp/lw-film/tools/piper/`，sha256
  `83a5268616ad0aa2d3e2b67158824b5e23b24e0973473ce28859c059457b824e`。
- 数据集许可：MODEL_CARD 载明 CC0（数据集 https://github.com/OHF-Voice/voice-datasets）；
  模型由 hifi_tts_92 基座微调。仓库级标签 license:mit 与单模型卡 CC0 并存，本片按更严的
  单模型卡口径记录（CC0 可商用）。保存的原始 MODEL_CARD 在
  `/var/tmp/lw-film/tools/piper/MODEL_CARD-chaowen.md`。
- 中文前端：`piper-tts[zh]` 的 g2pW（Apache-2.0，见发行包 LICENSE.g2pW-Apache-2.0）
  + unicode-rbnf。首次运行会把 g2pW 的 BERT 权重下载到本地缓存
  （render.py 将 HF_HOME 设为 `$LW_FILM_ROOT/raw/hf-cache`）；只下载公开权重，
  从不上传任何文案/素材。
- 非克隆：使用预置库存声音“超文”，不录音、不克隆任何人声音。

## 备选（未采用，记录原因）

- Piper 华严（huayan）：数据集许可 Unknown，不满足可商用门槛，弃用。
- Piper 小雅（xiao_ya）：数据集 Non-commercial，弃用。
- Kokoro-82M（Apache-2.0，代码与权重）：许可合格，但官方 VOICES.md 显示其中文声音
  训练仅分钟级、Overall Grade D，中文自然度可疑；仅当超文不可用时再评估实听。
- espeak-ng（GPLv3，_formant 合成，非神经网络）：仅作管线兜底，音质不适合正式配音，
  正式渲染若回退静默/该引擎，日志与报告必须明示，不得冒充神经 TTS 成品。

## 术语读音（TTS 输入替换，字幕不变）

GPU→G P U；xv6→X V 六；pi→派；ping→拼；vector_add→vector add；C++→C 加加。
替换表在 storyboard.json `ttsReplacements`。已实测替换变体在超文上均产生
可测的发音时长（未被吞字），正式出片前仍应实听一遍逐条验收。
