<script setup lang="ts">
// 恢复码展示框 + 一键复制小图标（锁屏「密码已重置」页 / 设置弹窗共用）。
// 复制走 Rust 的 app_lock_copy_recovery（内部用应用自己的剪贴板写入，带自写入回声指纹，
// 不会被本应用的剪贴板历史收进去）；浏览器预览下退回 navigator.clipboard。
import { onBeforeUnmount, ref } from 'vue'
import { Check, Copy } from '@lucide/vue'
import { isTauri, tauriApi } from '../api/tauri'

const props = defineProps<{ code: string }>()

const copied = ref(false)
const failed = ref(false)
let timer: number | undefined

async function copy() {
  if (!props.code) return
  failed.value = false
  try {
    if (isTauri()) {
      await tauriApi.appLockCopyRecovery(props.code)
    } else {
      await navigator.clipboard.writeText(props.code)
    }
    copied.value = true
    window.clearTimeout(timer)
    timer = window.setTimeout(() => {
      copied.value = false
    }, 1600)
  } catch {
    failed.value = true
    window.clearTimeout(timer)
    timer = window.setTimeout(() => {
      failed.value = false
    }, 1600)
  }
}

onBeforeUnmount(() => window.clearTimeout(timer))
</script>

<template>
  <div class="rc-box" :class="{ copied, failed }">
    <span class="rc-text">{{ code }}</span>
    <button
      type="button"
      class="rc-copy"
      :aria-label="copied ? '已复制' : failed ? '复制失败' : '复制恢复码'"
      :title="copied ? '已复制' : failed ? '复制失败' : '复制恢复码'"
      @click="copy"
    >
      <Check v-if="copied" :size="16" :stroke-width="2.4" />
      <Copy v-else :size="16" :stroke-width="1.9" />
      <span class="rc-copy-tip" aria-hidden="true">{{ copied ? '已复制' : failed ? '复制失败' : '' }}</span>
    </button>
  </div>
</template>

<style scoped>
.rc-box {
  width: 100%;
  box-sizing: border-box;
  display: flex;
  align-items: center;
  gap: 6px;
  padding: 8px 8px 8px 12px;
  border-radius: var(--radius-md);
  background: var(--bg-float-input);
}
.rc-text {
  flex: 1;
  min-width: 0;
  color: var(--text-1);
  font-family: ui-monospace, SFMono-Regular, Consolas, 'Liberation Mono', monospace;
  font-size: 1rem;
  font-weight: 600;
  letter-spacing: 0.06em;
  text-align: center;
  word-break: break-all;
  user-select: all;
}
.rc-copy {
  flex-shrink: 0;
  position: relative;
  width: 30px;
  height: 30px;
  display: inline-flex;
  align-items: center;
  justify-content: center;
  border: none;
  border-radius: 6px;
  background: transparent;
  color: var(--text-3);
  cursor: pointer;
  transition: color 0.15s, background 0.15s;
}
.rc-copy:hover {
  color: var(--brand-500);
  background: var(--brand-50);
}
.rc-box.copied .rc-copy {
  color: var(--c-green-ink);
}
.rc-box.failed .rc-copy {
  color: var(--c-red);
}
.rc-copy-tip {
  position: absolute;
  right: 0;
  bottom: calc(100% + 4px);
  padding: 2px 6px;
  border-radius: 4px;
  background: var(--bg-float-panel);
  color: var(--text-2);
  font-size: 0.6875rem;
  white-space: nowrap;
  pointer-events: none;
  opacity: 0;
  transition: opacity 0.15s;
  box-shadow: var(--shadow-card);
}
.rc-box.copied .rc-copy-tip,
.rc-box.failed .rc-copy-tip {
  opacity: 1;
}
</style>
