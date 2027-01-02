<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref } from 'vue'
import { ChevronDown, ExternalLink, FolderInput, FolderOpen, FolderPlus, Pencil, RefreshCw, Trash2 } from '@lucide/vue'
import type { Workspace } from '../api/tauri'

/**
 * 工作区切换器（ADR 0018）：触发按钮 = 当前工作区名；弹层列出全部工作区（名称 + 路径，目录失效标灰）
 * + 当前工作区的管理动作 + 「新建工作区…」。只管展示与交互：dialog 选目录 / 落库 / 切会话都在宿主
 * （ChatPanel）。抽屉 / 独立窗放头部、侧栏视图放左栏顶部——同一组件。
 */

const props = defineProps<{
  workspaces: readonly Workspace[]
  modelValue: number | null
}>()

const emit = defineEmits<{
  (e: 'update:modelValue', id: number): void
  (e: 'create'): void
  (e: 'open-dir', id: number): void
  (e: 'rename', id: number, name: string): void
  (e: 'relocate', id: number): void
  (e: 'delete', id: number): void
  (e: 'rebuild-default'): void
}>()

const current = computed(() => props.workspaces.find((w) => w.id === props.modelValue) ?? null)

const open = ref(false)
const btnRef = ref<HTMLButtonElement | null>(null)
const popRef = ref<HTMLElement | null>(null)
const pos = ref({ x: 0, y: 0, width: 280 })

// 行内重命名（速记文件夹树手感）：Enter / 失焦保存，Esc 取消
const renamingId = ref<number | null>(null)
const renameDraft = ref('')
// 删除两段式：第一击变「确认删除」，3s 内再击才删（速达小类删除同款口径，防误触）
const confirmDeleteId = ref<number | null>(null)
let confirmTimer: ReturnType<typeof setTimeout> | null = null
let btnObserver: ResizeObserver | null = null

function stopObserveBtn() {
  btnObserver?.disconnect()
  btnObserver = null
}

/** 弹层打开期间按钮尺寸变化（窗口缩放 / 侧栏宽度变化）→ 同步弹层宽度与位置 */
function observeBtn() {
  stopObserveBtn()
  const btn = btnRef.value
  if (!btn || typeof ResizeObserver === 'undefined') return
  btnObserver = new ResizeObserver(() => {
    if (!open.value) return
    const b = btn.getBoundingClientRect()
    const width = b.width
    const height = popRef.value?.offsetHeight ?? 0
    const vw = window.innerWidth
    const vh = window.innerHeight
    let x = b.left
    let y = b.bottom + 6
    if (x + width > vw - 8) x = Math.max(8, vw - 8 - width)
    if (height && y + height > vh - 8) y = Math.max(8, b.top - 6 - height)
    pos.value = { x, y, width }
  })
  btnObserver.observe(btn)
}

function toggle() {
  if (open.value) {
    open.value = false
    stopObserveBtn()
    return
  }
  void openMenu()
}

async function openMenu() {
  stopObserveBtn()
  open.value = true
  resetTransient()
  await nextTick()
  const b = btnRef.value?.getBoundingClientRect()
  if (!b) return
  // 弹层宽度跟触发按钮（显示工作区的按钮）保持一致
  const width = b.width
  // 先按按钮宽度设好弹层，再测高度——窄宽度下按钮文字可能换行、高度会变
  pos.value = { x: b.left, y: b.bottom + 6, width }
  await nextTick()
  const height = popRef.value?.offsetHeight ?? 320
  let x = b.left
  let y = b.bottom + 6
  const vw = window.innerWidth
  const vh = window.innerHeight
  if (x + width > vw - 8) x = Math.max(8, vw - 8 - width)
  if (y + height > vh - 8) y = Math.max(8, b.top - 6 - height)
  pos.value = { x, y, width }
  observeBtn()
}

function resetTransient() {
  renamingId.value = null
  renameDraft.value = ''
  confirmDeleteId.value = null
}

/** 点击弹层与按钮之外关闭（mousedown 阶段：先于列表项 click 收到，不会误触选项） */
function onDocMouseDown(e: MouseEvent) {
  if (!open.value) return
  const t = e.target as Node
  if (popRef.value?.contains(t) || btnRef.value?.contains(t)) return
  open.value = false
  stopObserveBtn()
}

function pick(id: number) {
  if (id !== props.modelValue) emit('update:modelValue', id)
  open.value = false
  stopObserveBtn()
}

function startRename(w: Workspace) {
  renamingId.value = w.id
  renameDraft.value = w.name
}

function commitRename() {
  const id = renamingId.value
  const name = renameDraft.value.trim()
  renamingId.value = null
  if (!id || !name || name === props.workspaces.find((w) => w.id === id)?.name) return
  emit('rename', id, name)
}

function onDelete(w: Workspace) {
  if (confirmDeleteId.value === w.id) {
    emit('delete', w.id)
    open.value = false
    return
  }
  confirmDeleteId.value = w.id
  if (confirmTimer) clearTimeout(confirmTimer)
  confirmTimer = setTimeout(() => {
    confirmDeleteId.value = null
  }, 3000)
}

onMounted(() => document.addEventListener('mousedown', onDocMouseDown))
onBeforeUnmount(() => {
  document.removeEventListener('mousedown', onDocMouseDown)
  stopObserveBtn()
  if (confirmTimer) clearTimeout(confirmTimer)
})
</script>

<template>
  <!-- 单根容器：Teleport 不渲染 DOM 但算一个根节点，多根时父级传 class 会落空 -->
  <div class="ws-root">
    <button
      ref="btnRef"
      class="ws-btn"
      :class="{ dead: current && !current.dir_exists }"
      type="button"
      :title="current ? `${current.name}\n${current.path}` : '工作区'"
      :aria-expanded="open"
      aria-haspopup="menu"
      @click="toggle"
    >
      <FolderOpen :size="13" :stroke-width="2" aria-hidden="true" />
      <span class="ws-name">{{ current?.name ?? '工作区' }}</span>
      <ChevronDown :size="12" class="ws-chev" :class="{ open }" aria-hidden="true" />
    </button>

    <Teleport to="body">
      <Transition name="wspop">
        <div
          v-if="open"
          ref="popRef"
          class="ws-pop"
          :style="{ left: pos.x + 'px', top: pos.y + 'px', width: pos.width + 'px' }"
          role="menu"
          aria-label="工作区"
        >
        <div class="ws-list">
          <div
            v-for="w in workspaces"
            :key="w.id"
            class="ws-item"
            :class="{ on: w.id === modelValue, dead: !w.dir_exists }"
            role="menuitem"
            :aria-selected="w.id === modelValue"
            @click="renamingId === w.id ? undefined : pick(w.id)"
          >
            <input
              v-if="renamingId === w.id"
              v-model="renameDraft"
              class="ws-rename"
              type="text"
              maxlength="60"
              aria-label="重命名工作区"
              @click.stop
              @keydown.enter.prevent="commitRename"
              @keydown.esc="renamingId = null"
              @blur="commitRename"
            />
            <span v-else class="ws-item-main">
              <span class="ws-item-name">
                {{ w.name }}
                <em v-if="w.is_default" class="ws-tag">默认</em>
              </span>
              <span class="ws-item-path" :title="w.path">{{ w.dir_exists ? w.path : '目录不存在' }}</span>
            </span>
          </div>
          <p v-if="workspaces.length === 0" class="ws-empty">还没有工作区</p>
        </div>

        <div v-if="current" class="ws-actions">
          <button class="ws-act" type="button" @click="emit('open-dir', current.id)">
            <ExternalLink :size="12" aria-hidden="true" /> 打开目录
          </button>
          <button class="ws-act" type="button" @click="startRename(current)">
            <Pencil :size="12" aria-hidden="true" /> 重命名
          </button>
          <button class="ws-act" type="button" @click="emit('relocate', current.id)">
            <FolderInput :size="12" aria-hidden="true" /> 重新定位
          </button>
          <button
            v-if="current.is_default && !current.dir_exists"
            class="ws-act"
            type="button"
            @click="emit('rebuild-default')"
          >
            <RefreshCw :size="12" aria-hidden="true" /> 重建目录
          </button>
          <button
            v-if="!current.is_default"
            class="ws-act danger"
            type="button"
            @click="onDelete(current)"
          >
            <Trash2 :size="12" aria-hidden="true" />
            {{ confirmDeleteId === current.id ? '确认删除（会话归入默认工作区）' : '删除工作区' }}
          </button>
        </div>

        <div class="ws-sep"></div>
        <button class="ws-act ws-new" type="button" @click="emit('create')">
          <FolderPlus :size="12" aria-hidden="true" /> 新建工作区…
        </button>
        </div>
      </Transition>
    </Teleport>
  </div>
</template>

<style scoped>
.ws-root {
  display: inline-flex;
  min-width: 0;
  max-width: 220px;
}
.ws-btn {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  width: 100%;
  min-width: 0;
  padding: 3px 8px;
  border: 1px solid transparent;
  border-radius: var(--radius-sm);
  background: transparent;
  color: var(--text-2);
  font-size: 0.75rem;
  font-family: inherit;
  cursor: pointer;
  transition: background 0.12s, border-color 0.12s, color 0.12s;
}
.ws-btn:hover,
.ws-btn[aria-expanded='true'] {
  background: var(--bg-card-soft);
  border-color: var(--border-soft);
  color: var(--text-1);
}
/* 目录失效：警告色提示（点击弹层里有「重新定位 / 重建目录」出口） */
.ws-btn.dead {
  color: var(--c-orange, #d97706);
}
.ws-name {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.ws-chev {
  flex: none;
  transition: transform 0.15s ease;
}
.ws-chev.open {
  transform: rotate(180deg);
}

/* 弹层：瞬态表面（允许 backdrop-filter，约定 19），口径同对话面板的会话菜单 */
.ws-pop {
  position: fixed;
  z-index: 330;
  min-width: 0;
  max-width: 100vw;
  padding: 6px;
  background: var(--bg-card);
  border: 1px solid var(--border-soft);
  border-radius: var(--radius-md);
  box-shadow: var(--shadow-dock);
  -webkit-backdrop-filter: var(--popover-filter);
  backdrop-filter: var(--popover-filter);
}
.ws-list {
  max-height: 260px;
  overflow-y: auto;
}
.ws-item {
  display: flex;
  align-items: center;
  padding: 6px 10px;
  border-radius: var(--radius-sm);
  cursor: pointer;
  color: var(--text-2);
  transition: background 0.12s, color 0.12s;
}
.ws-item:hover {
  background: var(--bg-card-soft);
  color: var(--text-1);
}
.ws-item.on {
  background: var(--brand-50);
  color: var(--brand-500);
}
.ws-item.dead .ws-item-path {
  color: var(--c-red);
}
.ws-item-main {
  display: flex;
  flex-direction: column;
  gap: 1px;
  min-width: 0;
  flex: 1;
}
.ws-item-name {
  font-size: 0.8125rem;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.ws-tag {
  margin-left: 6px;
  padding: 0 5px;
  border-radius: 999px;
  background: var(--bg-card-soft);
  color: var(--text-3);
  font-size: 0.625rem;
  font-style: normal;
  line-height: 1.5;
}
.ws-item.on .ws-tag {
  background: color-mix(in srgb, var(--brand-500) 14%, transparent);
}
.ws-item-path {
  font-size: 0.6875rem;
  color: var(--text-4);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.ws-rename {
  flex: 1;
  min-width: 0;
  border: 1px solid var(--brand-500);
  border-radius: var(--radius-sm);
  background: var(--input-bg);
  color: var(--text-1);
  font-size: 0.8125rem;
  font-family: inherit;
  padding: 3px 6px;
  outline: none;
}
.ws-empty {
  margin: 0;
  padding: 10px 12px;
  font-size: 0.75rem;
  color: var(--text-4);
  text-align: center;
}
.ws-actions {
  display: flex;
  flex-wrap: wrap;
  gap: 2px;
  margin-top: 4px;
  padding-top: 4px;
  border-top: 1px solid var(--border-soft);
}
.ws-act {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  max-width: 100%;
  white-space: normal;
  text-align: left;
  line-height: 1.35;
  padding: 6px 8px;
  border: none;
  border-radius: var(--radius-sm);
  background: transparent;
  color: var(--text-2);
  font-size: 0.75rem;
  font-family: inherit;
  cursor: pointer;
  transition: background 0.12s, color 0.12s;
}
.ws-act:hover {
  background: var(--bg-card-soft);
  color: var(--text-1);
}
.ws-act.danger {
  color: var(--c-red);
}
.ws-act.danger:hover {
  background: color-mix(in srgb, var(--c-red) 10%, transparent);
}
.ws-sep {
  height: 1px;
  margin: 4px;
  background: var(--border-soft);
}
.ws-new {
  width: 100%;
  color: var(--brand-500);
  font-weight: 600;
}
.ws-new:hover {
  background: var(--brand-50);
  color: var(--brand-500);
}

.wspop-enter-active,
.wspop-leave-active {
  transition: opacity 0.15s ease, transform 0.15s ease;
}
.wspop-enter-from,
.wspop-leave-to {
  opacity: 0;
  transform: translateY(-4px) scale(0.98);
}
</style>
