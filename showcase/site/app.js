// LabWeaver 品牌官网交互：场景选项卡、主片跳转、反馈模板。原生 DOM，无依赖。
// 初始状态写在 HTML 里：只有「课堂评测」面板可见，其余面板带 hidden，脚本只负责切换。

const SCENE_LABELS = {
  classroom: '课堂评测',
  xv6: 'xv6',
  network: '静态路由',
  gpu: 'GPU 训练',
  ai: '研究助手',
  scale: '百人实测',
  site: '这个官网',
}

const reducedMotion = window.matchMedia('(prefers-reduced-motion: reduce)')

/* ---------- 场景选项卡 ---------- */
const tablist = document.querySelector('[role="tablist"]')
const tabs = [...document.querySelectorAll('[role="tab"]')]
const panels = [...document.querySelectorAll('.scene-panel')]

function pauseVideos(root) {
  for (const video of root.querySelectorAll('video')) {
    if (!video.paused) video.pause()
  }
}

function selectScene(id, { focus = false, reveal = false } = {}) {
  for (const tab of tabs) {
    const selected = tab.dataset.scene === id
    if (!selected) pauseVideos(panels.find((panel) => panel.dataset.panel === tab.dataset.scene))
    tab.setAttribute('aria-selected', String(selected))
    tab.tabIndex = selected ? 0 : -1
    if (selected) {
      if (focus) tab.focus({ preventScroll: true })
      // 只在用户操作后把选项卡滚进选项卡条，页面加载时不滚动整页。
      if (reveal) tab.scrollIntoView({ block: 'nearest', inline: 'nearest', container: 'nearest' })
    }
  }
  for (const panel of panels) panel.hidden = panel.dataset.panel !== id
}

for (const tab of tabs) {
  tab.addEventListener('click', () => selectScene(tab.dataset.scene, { reveal: true }))
}

tablist?.addEventListener('keydown', (event) => {
  const current = tabs.indexOf(document.activeElement)
  if (current < 0) return
  let next = -1
  switch (event.key) {
    case 'ArrowRight': next = (current + 1) % tabs.length; break
    case 'ArrowLeft': next = (current - 1 + tabs.length) % tabs.length; break
    case 'Home': next = 0; break
    case 'End': next = tabs.length - 1; break
    default: return
  }
  // 选择跟随焦点：面板是现成内容，切换没有额外代价。
  event.preventDefault()
  selectScene(tabs[next].dataset.scene, { focus: true, reveal: true })
  history.replaceState(null, '', `#scene-${tabs[next].dataset.scene}`)
})

// 时间轴与其它「进入场景」链接：切换选项卡并把焦点移到场景标题。
document.addEventListener('click', (event) => {
  const link = event.target.closest('a[data-scene]')
  if (!link) return
  event.preventDefault()
  const id = link.dataset.scene
  selectScene(id, { reveal: true })
  history.replaceState(null, '', `#scene-${id}`)
  const panel = panels.find((candidate) => candidate.dataset.panel === id)
  const heading = panel?.querySelector('h3')
  heading?.setAttribute('tabindex', '-1')
  heading?.focus()
})

function sceneFromHash() {
  const id = /^#scene-([a-z0-9]+)$/.exec(window.location.hash)?.[1]
  return tabs.some((tab) => tab.dataset.scene === id) ? id : null
}

const initial = sceneFromHash()
selectScene(initial ?? 'classroom')
// 带 #scene-… 直接打开时，面板在脚本运行前是隐藏的，浏览器滚不到；这里补上定位。
if (initial) document.getElementById('scenes').scrollIntoView({ block: 'start' })
window.addEventListener('hashchange', () => {
  const id = sceneFromHash()
  if (id) selectScene(id, { reveal: true })
})

/* ---------- 主片跳转 ---------- */
const story = document.getElementById('story-video')

document.addEventListener('click', (event) => {
  const link = event.target.closest('a[data-seek]')
  if (!link || !story) return
  event.preventDefault()
  story.scrollIntoView({ block: 'center', behavior: reducedMotion.matches ? 'auto' : 'smooth' })
  story.currentTime = Number(link.dataset.seek)
  story.focus({ preventScroll: true })
  void story.play().catch(() => {})
})

// 同一时间只让一个视频播放。
document.addEventListener('play', (event) => {
  if (!(event.target instanceof HTMLVideoElement)) return
  for (const video of document.querySelectorAll('video')) {
    if (video !== event.target && !video.paused) video.pause()
  }
}, true)

/* ---------- 反馈模板 ---------- */
const form = document.getElementById('feedback-form')
const sceneField = document.getElementById('feedback-scene')
const textField = document.getElementById('feedback-text')
const status = document.getElementById('feedback-status')
const copyButton = document.getElementById('feedback-copy')
const downloadButton = document.getElementById('feedback-download')

function template(scene) {
  return [
    `场景：${SCENE_LABELS[scene] ?? scene}`,
    '步骤：按教程做到第几步时出现问题',
    '实际结果：页面或终端显示了什么（不要粘贴密钥、令牌、内网地址、UUID）',
    '期望：你希望怎样改进',
    '环境：浏览器与设备，例如 手机 Safari / 桌面 Chrome',
  ].join('\n')
}

let edited = false
textField?.addEventListener('input', () => { edited = true })

sceneField?.addEventListener('change', () => {
  if (!edited) textField.value = template(sceneField.value)
  if (status) status.textContent = ''
})

function announce(message) {
  if (status) status.textContent = message
}

copyButton?.addEventListener('click', async () => {
  try {
    await navigator.clipboard.writeText(textField.value)
    announce('已复制到剪贴板。请粘贴给你信任的管理员或反馈渠道。')
  } catch {
    textField.select()
    const copied = document.execCommand('copy')
    announce(copied ? '已复制到剪贴板。' : '浏览器不允许自动复制，请手动全选并复制上面的文本。')
  }
})

downloadButton?.addEventListener('click', () => {
  const blob = new Blob([`${textField.value}\n`], { type: 'text/plain;charset=utf-8' })
  const url = URL.createObjectURL(blob)
  const anchor = document.createElement('a')
  anchor.href = url
  anchor.download = `labweaver-feedback-${sceneField.value}.txt`
  document.body.append(anchor)
  anchor.click()
  anchor.remove()
  URL.revokeObjectURL(url)
  announce('已下载为文本文件。内容没有上传到任何服务器。')
})

form?.addEventListener('submit', (event) => event.preventDefault())
