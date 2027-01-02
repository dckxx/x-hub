<script setup lang="ts">
// 带「眼睛」显隐切换的密码输入框（锁屏 / 设置启动密码弹窗 / 云同步口令共用）。
// variant='lock' 走锁屏卡片的输入样式；'sync' 走云同步面板的紧凑输入样式；
// 默认 'field' 走设置弹窗的 field-input 观感。
import { ref } from 'vue'
import { Eye, EyeOff } from '@lucide/vue'

withDefaults(
  defineProps<{
    placeholder?: string
    ariaLabel?: string
    autocomplete?: string
    disabled?: boolean
    variant?: 'field' | 'lock' | 'sync'
  }>(),
  { variant: 'field' },
)

const model = defineModel<string>({ required: true })
const visible = ref(false)
const inputEl = ref<HTMLInputElement | null>(null)

defineExpose({
  focus: () => inputEl.value?.focus(),
})
</script>

<template>
  <div class="pw-wrap" :class="`pw-${variant}`">
    <input
      ref="inputEl"
      v-model="model"
      :type="visible ? 'text' : 'password'"
      :placeholder="placeholder"
      :aria-label="ariaLabel"
      :autocomplete="autocomplete"
      :disabled="disabled"
      spellcheck="false"
    />
    <button
      type="button"
      class="pw-eye"
      :aria-label="visible ? '隐藏密码' : '显示密码'"
      :title="visible ? '隐藏密码' : '显示密码'"
      :disabled="disabled"
      @click="visible = !visible"
    >
      <EyeOff v-if="visible" :size="16" :stroke-width="1.8" />
      <Eye v-else :size="16" :stroke-width="1.8" />
    </button>
  </div>
</template>

<style scoped>
.pw-wrap {
  position: relative;
  width: 100%;
}
.pw-wrap input {
  width: 100%;
  box-sizing: border-box;
  padding: 9px 38px 9px 12px;
  border: 1px solid var(--border-soft);
  border-radius: var(--radius-md);
  background: var(--input-bg);
  color: var(--text-1);
  font-size: 0.8125rem;
  font-family: inherit;
  outline: none;
  transition: border-color 0.15s, box-shadow 0.15s, background 0.15s;
}
.pw-wrap input::placeholder {
  color: var(--text-3);
}
.pw-wrap input:focus {
  border-color: var(--brand-500);
  box-shadow: var(--shadow-focus);
}
.pw-wrap input:disabled {
  opacity: 0.6;
}
.pw-lock input {
  background: var(--bg-float-input);
  font-size: 0.875rem;
}
/* 云同步口令：沿用 .sync-input 的紧凑观感（同步面板里的口令框） */
.pw-sync input {
  padding: 6px 32px 6px 10px;
  border-radius: var(--radius-sm, 6px);
  background: var(--bg-card);
  font-size: 0.8125rem;
}
.pw-sync input:focus {
  border-color: var(--accent, var(--text-3));
  box-shadow: none;
}
.pw-sync .pw-eye {
  right: 2px;
  width: 24px;
  height: 24px;
}
.pw-eye {
  position: absolute;
  right: 5px;
  top: 50%;
  transform: translateY(-50%);
  width: 28px;
  height: 28px;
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
.pw-eye:hover:not(:disabled) {
  color: var(--text-1);
  background: var(--bg-card-soft);
}
.pw-eye:disabled {
  opacity: 0.5;
  cursor: default;
}
</style>
