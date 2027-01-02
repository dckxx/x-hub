<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref } from 'vue'
import { getCurrentWindow } from '@tauri-apps/api/window'
import { MessageSquare } from '@lucide/vue'
import { isTauri, tauriApi } from '../api/tauri'
import type { ExtShortcutFired } from '../api/tauri'
import {
  isUnauthorizedMessage,
  requestOpenExtensionSettings,
  useExtensionFrame,
} from '../composables/useExtensionFrame'
import { hasLiveExtensionFrame, queueExtensionEvent, sendEventToExtension } from '../composables/themeTokens'
import { useTheme } from '../composables/useTheme'
import ExtensionFeedbackDialog from './ExtensionFeedbackDialog.vue'

// 独立扩展窗口也要应用宿主主题：否则根元素无 data-theme/--accent，
// 扩展 iframe 拉到的主题令牌是 :root 默认值，无法跟随用户换色/换主题
useTheme()

// 窗口 label 形如 ext-<id 的 base64url>；独立窗口自带系统标题栏，这里只渲染扩展内容。
// Rust 侧因窗口 label 只允许字母数字与 -/_ 等字符（扩展 id 含点号），用 base64url 编码。
function decodeExtWindowId(label: string): string {
  if (!label.startsWith('ext-')) return label
  let s = label.slice('ext-'.length)
  let b64 = s.replace(/-/g, '+').replace(/_/g, '/')
  while (b64.length % 4) b64 += '='
  try {
    return decodeURIComponent(
      atob(b64)
        .split('')
        .map((c) => '%' + c.charCodeAt(0).toString(16).padStart(2, '0'))
        .join(''),
    )
  } catch {
    return label.slice('ext-'.length) // 兼容旧未编码 label
  }
}

const label = getCurrentWindow().label
const extId = computed(() => decodeExtWindowId(label))

// 独立窗口拿不到主窗 provide 的 `showToast`（跨窗口注入不通用），自带一条最小提示：
// 扩展开外链失败（最典型 = 未声明 `open-url` 权限）时必须让用户看见原因，
// 否则表现就是「点了没反应」——正是这次要修的静默失败。
const toast = ref('')
let toastTimer: number | undefined
function showToast(msg: string) {
  toast.value = msg
  if (toastTimer !== undefined) clearTimeout(toastTimer)
  toastTimer = window.setTimeout(() => {
    toast.value = ''
  }, 2600)
}
onBeforeUnmount(() => {
  if (toastTimer !== undefined) clearTimeout(toastTimer)
})

const { frameRef, frameSandbox, loading, error } = useExtensionFrame(
  () => extId.value,
  () => null,
  showToast,
)
// frameRef 仅用于模板 ref 绑定（vue-tsc 不把模板 ref 计为读取，此处显式保留引用通过 noUnusedLocals）
void frameRef

// 扩展快捷键命中 window / background 形态（window 形态 Rust 侧已负责建窗 / 显示本窗；
// background 不显示、只投事件）：独立窗是另一个 WebView 的 JS 上下文，主窗的帧注册表投递
// 不到，必须在这里自己投递。帧已活直接 postMessage，刚建窗还没活就入队，由 useExtensionFrame
// 在首条桥消息后补投。background 的分工：独立窗存在就归这里（此时 payload.windowOpen 恒真）
let unlistenExtShortcut: (() => void) | null = null
let extShortcutUnmounted = false
onMounted(async () => {
  if (!isTauri()) return
  try {
    const { listen } = await import('@tauri-apps/api/event')
    const un = await listen<ExtShortcutFired>('ext-shortcut', (e) => {
      const p = e.payload
      if (!p || p.extId !== extId.value || (p.surface !== 'window' && p.surface !== 'background')) return
      const payload = { action: p.actionId, surface: p.surface }
      if (hasLiveExtensionFrame(extId.value)) sendEventToExtension(extId.value, 'shortcut', payload, p.surface)
      else queueExtensionEvent(extId.value, 'shortcut', payload, 'window')
    })
    // listen 解析前组件已卸载：立刻注销，避免泄漏
    if (extShortcutUnmounted) un()
    else unlistenExtShortcut = un
    // 首次按快捷键建窗时事件早于本窗监听注册：Rust 侧暂存了这次动作，挂载后取走补投
    try {
      const pending = await tauriApi.takePendingExtShortcut(extId.value)
      for (const p of pending) {
        if (!p || p.extId !== extId.value || (p.surface !== 'window' && p.surface !== 'background')) continue
        const payload = { action: p.actionId, surface: p.surface }
        if (hasLiveExtensionFrame(extId.value)) sendEventToExtension(extId.value, 'shortcut', payload, p.surface)
        else queueExtensionEvent(extId.value, 'shortcut', payload, 'window')
      }
    } catch {
      /* 老后端无此命令：不影响扩展本体 */
    }
  } catch {
    /* 监听失败不影响扩展本体 */
  }
})
onBeforeUnmount(() => {
  extShortcutUnmounted = true
  unlistenExtShortcut?.()
})

// service 后端未授权时宿主拦截入口加载：错误态给「去授权」（广播全局事件，主窗接手弹设置）
const unauthorized = computed(() => isUnauthorizedMessage(error.value))

// 出错态反馈：独立窗口里没有注入的 showToast，成功提示走本窗口自带的那条
const feedbackOpen = ref(false)
</script>

<template>
  <div class="extension-window">
    <div v-if="loading" class="ew-state">
      <p>正在加载扩展…</p>
    </div>
    <div v-else-if="error" class="ew-state">
      <p class="ew-error">{{ error }}</p>
      <div class="ew-actions">
        <button v-if="unauthorized" class="ghost-btn" type="button" @click="requestOpenExtensionSettings(extId)">
          去授权
        </button>
        <button class="ghost-btn" type="button" @click="feedbackOpen = true">
          <MessageSquare :size="14" :stroke-width="2" aria-hidden="true" />
          反馈问题
        </button>
      </div>
    </div>
    <iframe
      v-show="!loading && !error"
      ref="frameRef"
      class="ew-frame"
      title="扩展窗口"
      :sandbox="frameSandbox"
    />
    <div v-if="toast" class="ew-toast">{{ toast }}</div>

    <!-- 出错态反馈：只拿得到 extId，扩展名/版本由弹窗按 id 现查；诊断默认勾选 -->
    <ExtensionFeedbackDialog
      v-model:visible="feedbackOpen"
      :ext-id="extId"
      :default-diagnostics="true"
      @submitted="showToast('反馈已提交，开发者可在收件箱看到')"
    />
  </div>
</template>

<style scoped>
.extension-window {
  height: 100vh;
  width: 100vw;
  display: flex;
  flex-direction: column;
  overflow: hidden;
  background: transparent;
}
.ew-frame {
  flex: 1;
  /* 同 ExtensionView：替换元素的自动最小高度 = iframe 固有高度（150px），
     窗口高度小于它时会被裁，显式 min-height: 0 才能收缩 */
  min-height: 0;
  width: 100%;
  border: 0;
  background: transparent;
}
.ew-state {
  flex: 1;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 10px;
  color: var(--text-3);
  font-size: 0.8125rem;
}
.ew-actions {
  display: flex;
  align-items: center;
  gap: 8px;
}
.ew-error {
  color: var(--c-red);
}
/* 独立窗口的最小 toast：底部居中浮层，样式对齐宿主主窗 toast 的口径（深底浅字 + 圆角 + 落影） */
.ew-toast {
  position: fixed;
  left: 50%;
  bottom: 24px;
  transform: translateX(-50%);
  max-width: min(520px, calc(100vw - 48px));
  padding: 8px 14px;
  border-radius: var(--radius-lg, 10px);
  background: var(--frost-surface, rgba(28, 28, 30, 0.92));
  color: var(--text-1);
  font-size: 0.8125rem;
  box-shadow: var(--shadow-card);
  z-index: 50;
}
</style>
