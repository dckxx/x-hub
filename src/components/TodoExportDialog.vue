<script setup lang="ts">
import { onBeforeUnmount, ref, toRef, watch } from 'vue'
import { useFocusTrap } from '../composables/useFocusTrap'
import AppSelect, { type AppSelectOption } from './AppSelect.vue'
import { TODO_EXPORT_FORMATS, type TodoExportFormat } from '../utils/todoExport'

/**
 * 待办导出弹窗（2026-12-30 改版：原先只在「全部」范围弹、两个出口、仅 Markdown）。
 * 三个维度 + 一个范围勾选，导出动作由宿主（TodoView）执行，本组件只管收集选项：
 * - 内容：未完成 / 已完成 / 全部（三选一）；
 * - 年月：下拉，默认「全部时间」——未完成按截止（无截止按创建）、已完成按完成时间归档；
 * - 格式：Markdown（默认）/ Excel；
 * - 仅当前列表范围：视图带时间范围或标签筛选时出现（默认勾上，所见即所得）。
 * 选项对象由宿主持有（v-model:options）：宿主据此实时算命中条数回传 `count`，并在打开时设默认值；
 * 格式刻意不在每次打开时重置——用户选定 Excel 后下次仍是 Excel。
 */
export type TodoExportScope = 'pending' | 'done' | 'all'

export interface TodoExportOptions {
  scope: TodoExportScope
  /** 年月归档键 `YYYY-M`（exportMonthKeyOf 同格式）；'' = 全部时间 */
  month: string
  format: TodoExportFormat
  /** 仅当前列表范围（视图的时间范围 + 标签筛选） */
  limitView: boolean
}

const props = defineProps<{
  visible: boolean
  /** 导出进行中（保存对话框开着 / 落盘中）：禁用全部交互 */
  busy: boolean
  /** 年月下拉选项，首项为「全部时间」(value '')，其后按年月倒序 */
  monthOptions: readonly AppSelectOption[]
  /** 当前选项下命中的顶级待办数（宿主实时算） */
  count: number
  /** 视图是否有可引用的列表范围（时间范围非「全部」或带标签筛选）：有才显示勾选项 */
  hasViewScope: boolean
  /** 勾选项的范围说明，如「本周 · 标签：工作」 */
  viewScopeLabel: string
}>()

const opts = defineModel<TodoExportOptions>('options', { required: true })
const emit = defineEmits<{ confirm: []; cancel: [] }>()

const SCOPES: ReadonlyArray<{ value: TodoExportScope; label: string }> = [
  { value: 'pending', label: '未完成' },
  { value: 'done', label: '已完成' },
  { value: 'all', label: '全部' },
]

const cardRef = ref<HTMLElement | null>(null)
useFocusTrap(toRef(props, 'visible'), cardRef)

/** Esc 关闭（焦点陷阱只管 Tab；与 ConfirmDialog / ExportNoteDialog 同一口径）。
 *  不挂 Enter 确认：年月下拉打开时 Enter 是「选中当前项」，会和导出撞键 */
function onKeydown(e: KeyboardEvent) {
  if (!props.visible || props.busy) return
  if (e.key === 'Escape') {
    e.preventDefault()
    emit('cancel')
  }
}
watch(
  () => props.visible,
  (on) => {
    if (typeof window === 'undefined') return
    if (on) window.addEventListener('keydown', onKeydown)
    else window.removeEventListener('keydown', onKeydown)
  },
  { immediate: true },
)
onBeforeUnmount(() => {
  if (typeof window !== 'undefined') window.removeEventListener('keydown', onKeydown)
})

function onLimitToggle(e: Event) {
  opts.value.limitView = (e.target as HTMLInputElement).checked
}
function onFormatChange(value: TodoExportFormat) {
  opts.value.format = value
}
</script>

<template>
  <Teleport to="body">
    <div v-if="visible" class="modal-mask" data-floating-surface @click.self="!busy && emit('cancel')">
      <div ref="cardRef" class="modal-card txd-card" role="dialog" aria-modal="true">
        <h2 class="txd-title">导出待办</h2>

        <!-- 内容三选一 -->
        <div class="txd-row">
          <span class="txd-label">内容</span>
          <div class="txd-seg" role="radiogroup" aria-label="导出内容">
            <button
              v-for="s in SCOPES"
              :key="s.value"
              type="button"
              role="radio"
              :aria-checked="opts.scope === s.value"
              :class="{ on: opts.scope === s.value }"
              :disabled="busy"
              @click="opts.scope = s.value"
            >
              {{ s.label }}
            </button>
          </div>
        </div>

        <!-- 年月：默认全部时间；口径写在下方一行，选「已完成」时用户知道是按完成时间算 -->
        <div class="txd-row">
          <span class="txd-label">年月</span>
          <AppSelect
            class="txd-month"
            compact
            :model-value="opts.month"
            :options="monthOptions"
            :disabled="busy"
            aria-label="导出年月"
            @update:model-value="(v: string) => (opts.month = v)"
          />
        </div>
        <p class="txd-note">未完成按截止时间归档（无截止按创建时间），已完成按完成时间归档。</p>

        <!-- 仅当前列表范围：视图带范围/标签筛选时才有意义 -->
        <label v-if="hasViewScope" class="txd-check">
          <input type="checkbox" :checked="opts.limitView" :disabled="busy" @change="onLimitToggle" />
          仅当前列表范围（{{ viewScopeLabel }}）
        </label>

        <!-- 格式：Markdown 默认；Excel 每项信息独立成列 -->
        <div class="txd-row txd-row--top">
          <span class="txd-label">格式</span>
          <div class="txd-formats" role="radiogroup" aria-label="导出格式">
            <label
              v-for="f in TODO_EXPORT_FORMATS"
              :key="f.value"
              class="txd-format"
              :class="{ on: opts.format === f.value }"
            >
              <input
                type="radio"
                name="todo-export-format"
                :value="f.value"
                :checked="opts.format === f.value"
                :disabled="busy"
                @change="onFormatChange(f.value)"
              />
              <span class="txd-format-label">{{ f.label }}</span>
              <span class="txd-format-desc">{{ f.desc }}</span>
            </label>
          </div>
        </div>

        <div class="txd-foot">
          <span class="txd-count">共 {{ count }} 条</span>
          <span class="txd-spacer"></span>
          <button type="button" class="txd-btn" :disabled="busy" @click="emit('cancel')">取消</button>
          <button
            type="button"
            class="txd-btn primary"
            :disabled="busy || count === 0"
            @click="emit('confirm')"
          >
            {{ busy ? '导出中…' : '导出' }}
          </button>
        </div>
      </div>
    </div>
  </Teleport>
</template>

<style scoped>
.txd-card {
  width: min(440px, calc(100vw - 48px));
}
.txd-title {
  margin: 0 0 14px;
  font-size: 0.95rem;
  font-weight: 700;
  color: var(--text-1);
}
.txd-row {
  display: flex;
  align-items: center;
  gap: 12px;
  margin-bottom: 10px;
}
.txd-row--top {
  align-items: flex-start;
  margin-top: 4px;
}
.txd-label {
  flex: none;
  width: 32px;
  font-size: 0.78rem;
  color: var(--text-3);
}
/* 内容三选一：沿用视图工具栏 .tv-seg 的尺寸语言（同一种分段控件不换皮） */
.txd-seg {
  display: inline-flex;
  border: 1px solid var(--border-soft);
  border-radius: var(--radius-md);
  overflow: hidden;
}
.txd-seg button {
  padding: 5px 14px;
  font-size: 0.76rem;
  border: none;
  background: transparent;
  color: var(--text-3);
  cursor: pointer;
  transition: background 0.15s, color 0.15s;
}
.txd-seg button:hover:not(.on):not(:disabled) {
  color: var(--text-1);
  background: var(--bg-card-soft);
}
.txd-seg button.on {
  background: var(--brand-500);
  color: #fff;
  font-weight: 600;
}
.txd-seg button:disabled {
  opacity: 0.5;
  cursor: default;
}
/* AppSelect 模板根是 fragment，父级 scoped 规则匹配不到触发器——按 AppSelect 注释用 :deep 穿透 */
.txd-card :deep(.txd-month) {
  min-width: 150px;
}
/* 口径说明对齐到控件列（label 宽 32 + gap 12） */
.txd-note {
  margin: -4px 0 10px 44px;
  font-size: 0.7rem;
  line-height: 1.55;
  color: var(--text-4);
}
.txd-check {
  display: flex;
  align-items: center;
  gap: 7px;
  margin: 0 0 10px 44px;
  font-size: 0.76rem;
  color: var(--text-2);
  cursor: pointer;
}
.txd-check input {
  margin: 0;
  accent-color: var(--brand-500);
}
/* 格式卡：与速记 ExportNoteDialog 的 .export-opt 同一视觉（radio + 名称 + 一句说明） */
.txd-formats {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 6px;
}
.txd-format {
  display: grid;
  grid-template-columns: auto 1fr;
  grid-template-rows: auto auto;
  column-gap: 10px;
  align-items: center;
  padding: 8px 12px;
  border: 1px solid var(--border-soft);
  border-radius: var(--radius-md);
  cursor: pointer;
  transition: border-color 0.15s, background 0.15s;
}
.txd-format:hover {
  background: var(--bg-card-soft);
}
.txd-format.on {
  border-color: var(--brand-500);
  background: var(--bg-card-soft);
}
.txd-format input {
  grid-row: 1 / span 2;
  margin: 0;
  accent-color: var(--brand-500);
}
.txd-format-label {
  font-size: 0.78rem;
  font-weight: 600;
  color: var(--text-1);
}
.txd-format.on .txd-format-label {
  color: var(--brand-500);
}
.txd-format-desc {
  font-size: 0.72rem;
  color: var(--text-3);
  margin-top: 1px;
}
.txd-foot {
  display: flex;
  align-items: center;
  gap: 8px;
  margin-top: 16px;
}
.txd-count {
  font-size: 0.74rem;
  color: var(--text-3);
}
.txd-spacer {
  flex: 1;
}
.txd-btn {
  padding: 6px 13px;
  font-size: 0.76rem;
  border: 1px solid var(--border-soft);
  border-radius: var(--radius-md);
  background: var(--bg-card-soft);
  color: var(--text-2);
  cursor: pointer;
  transition: background 0.18s, color 0.18s, border-color 0.18s;
}
.txd-btn:hover:not(:disabled) {
  color: var(--text-1);
  border-color: var(--border-strong);
}
.txd-btn.primary {
  background: var(--brand-500);
  border-color: var(--brand-500);
  color: #fff;
  font-weight: 600;
}
.txd-btn.primary:hover:not(:disabled) {
  color: #fff;
  filter: brightness(1.06);
}
.txd-btn:disabled {
  opacity: 0.45;
  cursor: default;
}
</style>
