<script setup lang="ts">
// 应用根壳：主窗口渲染完整首页；便签浮窗（sticky-*）、倒计时浮窗（countdown-*)与剪贴板浮层（clipboard）渲染独立小窗
// ⚠️ 路由必须用 webview label 而非 window label（getCurrentWindow().label）：速达独立浏览器
// 的 chrome 页是池窗口（suda-web-{i}）的子 webview，窗口 label 是 suda-web-{i}、webview label
// 才是 suda-web-{i}-chrome——用窗口 label 会匹配不上 chrome 正则，落到兜底把整个工作台
// 渲染进浏览器窗口（实测踩过）。单 webview 窗口两类 label 恒等，统一用 webview label 无副作用。
import { getCurrentWebview } from '@tauri-apps/api/webview'
import { listen } from '@tauri-apps/api/event'
import { defineAsyncComponent, onBeforeUnmount, onMounted } from 'vue'
import Index from './index/index.vue'
import DetachedStickyWindow from './components/DetachedStickyWindow.vue'
import CountdownFloat from './components/CountdownFloat.vue'
import ExtensionWindow from './components/ExtensionWindow.vue'
import PromptFloat from './components/PromptFloat.vue'
import TodoFloat from './components/TodoFloat.vue'
import UpdateCheckDialog from './components/UpdateCheckDialog.vue'
import WindowResizeEdges from './components/WindowResizeEdges.vue'
import AppLockScreen from './components/AppLockScreen.vue'
import { requestAppLock, syncPendingRestoreLock } from './composables/useAppLock'

// 内存优化（2026-11）：这些窗口各自有独立轻量入口（clipboard.html / chat.html /
// pin.html / recorder.html / notice.html / ball.html / chrome.html），index.html
// 里的同名分支只是兜底。此前静态 import 会把它们的 JS/CSS 拉进 index.html 的
// 静态依赖图——主窗、便签、倒计时、扩展窗每个 renderer 都要白白解析执行一遍。
// 改为异步组件：分支永不命中就不加载，命中时才拉 chunk（兜底行为不变）。
const ClipboardOverlay = defineAsyncComponent(() => import('./components/ClipboardOverlay.vue'))
const FloatingBallWindow = defineAsyncComponent(() => import('./components/FloatingBallWindow.vue'))
const ChatWindow = defineAsyncComponent(() => import('./components/ChatWindow.vue'))
const NoticeOverlay = defineAsyncComponent(() => import('./components/NoticeOverlay.vue'))
const RecorderOverlay = defineAsyncComponent(() => import('./components/RecorderOverlay.vue'))
const RecorderControl = defineAsyncComponent(() => import('./components/RecorderControl.vue'))
const PinShotWindow = defineAsyncComponent(() => import('./components/PinShotWindow.vue'))
const BrowserChrome = defineAsyncComponent(() => import('./components/BrowserChrome.vue'))
import { isTauri } from './api/tauri'
import { useScrollbarHover } from './composables/useScrollbarHover'
import { useDialogDrag } from './composables/useDialogDrag'

const label = isTauri() ? getCurrentWebview().label : ''
const isMainWindow = label === 'main'
const isStickyWindow = label.startsWith('sticky-')
const isCountdownFloat = label.startsWith('countdown-')
const isClipboardOverlay = label === 'clipboard'
const isExtensionWindow = label.startsWith('ext-')
const isPromptFloat = label === 'prompt-float'
const isTodoFloat = label === 'todo-float'
const isFloatingBall = label === 'floating-ball'
const isChatWindow = label === 'chat'
const isNoticeWindow = label === 'notice'
// 截图 / GIF 录屏（recorder.rs）：选区覆盖层与录制控制条，两窗由后端预创建复用
const isRecorderOverlay = label === 'recorder-overlay'
const isRecorderControl = label === 'recorder-control'
// 贴图窗口（盯住功能）：pin-shot-{0..2} 池，每张钉屏贴图一个窗口
const isPinShotWindow = label.startsWith('pin-shot-')
// 速达独立应用内浏览器（ADR 0011）：chrome webview 渲染顶栏；content webview 只加载
// 外站页面，不会加载本 SPA，但万一误加载也渲染空白兜底（绝不能落到 Index 整窗 UI）
const isSudaBrowserChrome = /^suda-web-\d+-chrome$/.test(label)
const isSudaBrowserContent = /^suda-web-\d+-content$/.test(label)
// 主窗标记：CSS 据此把页面底色画到 #app（而不是 body），才可能裁出圆角外框
// （窗口 transparent，圆角外透出桌面）。见 themeCore.applyWorkbenchRounded
if (isTauri() && isMainWindow) document.documentElement.dataset.mainWindow = '1'

// 任务管理器身份：Win11 任务管理器的 WebView2 列表按「页面标题」命名各 renderer，
// 这些窗口共用 index.html 时全部显示「个人效率工作台」分不清谁是谁——按 label
// 设置 document.title。只改页面标题，不影响任务栏/Alt+Tab 的原生窗口标题
// （那来自 tauri 侧的窗口 title，wry 不监听 DocumentTitleChanged）。
// 悬浮球/通知/chrome 页走轻量入口，各自 html 里已带独立标题，不经这里。
if (isTauri()) {
  document.title = isMainWindow
    ? 'x-hub 主窗'
    : isChatWindow
      ? 'x-hub 对话'
      : isClipboardOverlay
        ? 'x-hub 剪贴板'
        : isPromptFloat
          ? 'x-hub 提示词'
          : isTodoFloat
            ? 'x-hub 待办'
            : isExtensionWindow
              ? 'x-hub 扩展'
              : isStickyWindow
                ? 'x-hub 便签'
                : isCountdownFloat
                  ? 'x-hub 倒计时'
                  : isRecorderOverlay
                    ? 'x-hub 截图选区'
                    : isRecorderControl
                      ? 'x-hub 录制'
                      : isPinShotWindow
                        ? 'x-hub 贴图'
                        : document.title
}

// 主窗口：记录最后聚焦的可编辑元素。剪贴板浮层粘贴到主窗口输入框时，
// Rust 侧会派发 clipboard-paste-request（带内容），这里直接把内容插回原输入框。
// 不依赖窗口激活/焦点时序——WebView2 内恢复焦点后再注入 Ctrl+V 并不可靠。
let lastEditable: HTMLElement | null = null
let unlistenPasteRequest: (() => void) | null = null
let unlistenLockRequest: (() => void) | null = null

function onFocusIn(e: FocusEvent) {
  const t = e.target as HTMLElement
  if (t.closest('input, textarea, [contenteditable]')) lastEditable = t
}

// 光标处插入文本并派发 input 事件驱动 v-model（无焦点时 setRangeText 同样生效）
function insertTextAtCaret(el: HTMLElement, text: string) {
  if (el instanceof HTMLTextAreaElement || el instanceof HTMLInputElement) {
    el.focus()
    const start = el.selectionStart ?? el.value.length
    const end = el.selectionEnd ?? start
    el.setRangeText(text, start, end, 'end')
    el.dispatchEvent(new InputEvent('input', { bubbles: true, inputType: 'insertText', data: text }))
    return
  }
  if (el.isContentEditable) {
    const sel = window.getSelection()
    if (sel && sel.rangeCount > 0 && el.contains(sel.anchorNode)) {
      const range = sel.getRangeAt(0)
      range.deleteContents()
      range.insertNode(document.createTextNode(text))
      range.collapse(false)
      sel.removeAllRanges()
      sel.addRange(range)
    } else {
      el.appendChild(document.createTextNode(text))
    }
    el.dispatchEvent(new InputEvent('input', { bubbles: true, inputType: 'insertText', data: text }))
  }
}

// ---- 滚动条 hover 显隐：抽到 composable，轻量壳窗口（chat.html / clipboard.html）也复用 ----
useScrollbarHover()
// ---- 弹窗拖动：所有 .modal-card 都能按住非控件区域拖走（各窗口通用） ----
useDialogDrag()

onMounted(async () => {
  if (!isTauri() || !isMainWindow) return
  document.addEventListener('focusin', onFocusIn)
  unlistenPasteRequest = await listen('clipboard-paste-request', (e) => {
    const payload = (e.payload ?? {}) as { content?: string; html?: string | null }
    if (!payload.content) return
    const target = lastEditable
    if (target && document.contains(target)) {
      insertTextAtCaret(target, payload.content)
    }
  })
  // 启动密码：主窗从隐藏/最小化恢复时，后端按「恢复时需要密码」开关发这个事件
  unlistenLockRequest = await listen('app-lock-requested', () => {
    requestAppLock()
  })
  // 监听挂上后补读一次后端锁存位：恢复事件早于本监听（或页面重载）时也能补上锁屏
  void syncPendingRestoreLock()
})

onBeforeUnmount(() => {
  document.removeEventListener('focusin', onFocusIn)
  unlistenPasteRequest?.()
  unlistenLockRequest?.()
})
</script>

<template>
  <ClipboardOverlay v-if="isClipboardOverlay" />
  <CountdownFloat v-else-if="isCountdownFloat" />
  <DetachedStickyWindow v-else-if="isStickyWindow" />
  <ExtensionWindow v-else-if="isExtensionWindow" />
  <PromptFloat v-else-if="isPromptFloat" />
  <TodoFloat v-else-if="isTodoFloat" />
  <FloatingBallWindow v-else-if="isFloatingBall" />
  <ChatWindow v-else-if="isChatWindow" />
  <NoticeOverlay v-else-if="isNoticeWindow" />
  <RecorderOverlay v-else-if="isRecorderOverlay" />
  <RecorderControl v-else-if="isRecorderControl" />
  <PinShotWindow v-else-if="isPinShotWindow" />
  <BrowserChrome v-else-if="isSudaBrowserChrome" />
  <div v-else-if="isSudaBrowserContent" class="suda-content-blank" />
  <Index v-else />
  <!-- 启动密码 / 主窗锁屏：只挂主窗，盖住主窗全部内容（不锁 AI 对话/便签等独立窗） -->
  <AppLockScreen v-if="isMainWindow" />
  <!-- 主窗 8 方向隐形缩放边缘：0.8.1 起 shadow=false 后宿主收不到边缘命中，拖边调大小失效， -->
  <!-- 用透明覆盖条 + startResizeDragging 补回（最大化/全屏自动隐藏，见组件注释） -->
  <WindowResizeEdges v-if="isMainWindow" />
  <UpdateCheckDialog v-if="isMainWindow" />
</template>
