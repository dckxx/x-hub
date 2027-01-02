<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, onMounted, ref } from 'vue'
import { BookOpen, Check, ChevronDown } from '@lucide/vue'

export interface KbScopeOption {
  value: string
  label: string
  group?: string
}

/**
 * 知识库范围切换器：知识库问答会话的左上角标识（替代工作区名）。
 * 只显示「知识库」，点击下拉选择知识库范围（全部资料 / 集合 / 文档）；
 * 不是独立工作区，仅作为当前会话的标识。
 */
const props = defineProps<{
  options: readonly KbScopeOption[]
  modelValue: string
  /** 当前范围的展示名（用于 title 提示） */
  scopeLabel?: string
}>()

const emit = defineEmits<{ (e: 'update:modelValue', value: string): void }>()

const open = ref(false)
const btnRef = ref<HTMLButtonElement | null>(null)
const popRef = ref<HTMLElement | null>(null)
const pos = ref({ x: 0, y: 0, width: 280 })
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

/** 按 group 分组（保持出现顺序；空 group 的项归入无标题组） */
const groups = computed(() => {
  const out: { name: string; items: KbScopeOption[] }[] = []
  for (const o of props.options) {
    const g = o.group ?? ''
    let bucket = out.find((x) => x.name === g)
    if (!bucket) {
      bucket = { name: g, items: [] }
      out.push(bucket)
    }
    bucket.items.push(o)
  }
  return out
})

function toggle() {
  if (open.value) {
    open.value = false
    return
  }
  void openMenu()
}

async function openMenu() {
  stopObserveBtn()
  open.value = true
  await nextTick()
  const b = btnRef.value?.getBoundingClientRect()
  if (!b) return
  // 弹层宽度跟触发按钮（显示知识库的按钮）保持一致
  const width = b.width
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

/** 点击弹层与按钮之外关闭（mousedown 阶段：先于列表项 click 收到，不会误触选项） */
function onDocMouseDown(e: MouseEvent) {
  if (!open.value) return
  const t = e.target as Node
  if (popRef.value?.contains(t) || btnRef.value?.contains(t)) return
  open.value = false
}

function pick(v: string) {
  if (v !== props.modelValue) emit('update:modelValue', v)
  open.value = false
}

onMounted(() => document.addEventListener('mousedown', onDocMouseDown))
onBeforeUnmount(() => document.removeEventListener('mousedown', onDocMouseDown))
onBeforeUnmount(stopObserveBtn)
</script>

<template>
  <div class="kbsw-root">
    <button
      ref="btnRef"
      class="kbsw-btn"
      type="button"
      :title="scopeLabel ? `知识库 · ${scopeLabel}` : '知识库'"
      :aria-expanded="open"
      aria-haspopup="menu"
      @click="toggle"
    >
      <BookOpen :size="13" :stroke-width="2" aria-hidden="true" />
      <span class="kbsw-name">知识库</span>
      <ChevronDown :size="12" class="kbsw-chev" :class="{ open }" aria-hidden="true" />
    </button>

    <Teleport to="body">
      <Transition name="kbswpop">
        <div
          v-if="open"
          ref="popRef"
          class="kbsw-pop"
          :style="{ left: pos.x + 'px', top: pos.y + 'px', width: pos.width + 'px' }"
          role="menu"
          aria-label="知识库"
        >
          <template v-for="g in groups" :key="g.name">
            <div v-if="g.name" class="kbsw-group">{{ g.name }}</div>
            <button
              v-for="o in g.items"
              :key="o.value"
              class="kbsw-item"
              :class="{ on: o.value === modelValue }"
              type="button"
              role="menuitemradio"
              :aria-checked="o.value === modelValue"
              @click="pick(o.value)"
            >
              <span class="kbsw-item-label">{{ o.label }}</span>
              <Check v-if="o.value === modelValue" :size="12" aria-hidden="true" />
            </button>
          </template>
        </div>
      </Transition>
    </Teleport>
  </div>
</template>

<style scoped>
.kbsw-root {
  display: inline-flex;
  min-width: 0;
  max-width: 220px;
}
.kbsw-btn {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  width: 100%;
  min-width: 0;
  padding: 3px 8px;
  border: 1px solid transparent;
  border-radius: var(--radius-sm);
  background: transparent;
  color: var(--brand-600);
  font-size: 0.75rem;
  font-family: inherit;
  cursor: pointer;
  transition: background 0.12s, border-color 0.12s, color 0.12s;
}
.kbsw-btn:hover,
.kbsw-btn[aria-expanded='true'] {
  background: var(--bg-card-soft);
  border-color: var(--border-soft);
  color: var(--brand-600);
}
.kbsw-name {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-weight: 600;
}
.kbsw-chev {
  flex: none;
  transition: transform 0.15s ease;
}
.kbsw-chev.open {
  transform: rotate(180deg);
}
/* 弹层：瞬态表面（允许 backdrop-filter，约定 19），口径同工作区切换器 */
.kbsw-pop {
  position: fixed;
  z-index: 330;
  min-width: 0;
  max-width: 100vw;
  max-height: 360px;
  overflow-y: auto;
  padding: 6px;
  background: var(--bg-card);
  border: 1px solid var(--border-soft);
  border-radius: var(--radius-md);
  box-shadow: var(--shadow-dock);
  -webkit-backdrop-filter: blur(18px) saturate(160%);
  backdrop-filter: blur(18px) saturate(160%);
}
.kbsw-group {
  padding: 6px 10px 2px;
  font-size: 0.6875rem;
  color: var(--text-4);
}
.kbsw-item {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  width: 100%;
  padding: 6px 10px;
  border: none;
  border-radius: var(--radius-sm);
  background: transparent;
  color: var(--text-2);
  font-size: 0.8125rem;
  font-family: inherit;
  text-align: left;
  cursor: pointer;
  transition: background 0.12s, color 0.12s;
}
.kbsw-item:hover {
  background: var(--bg-card-soft);
  color: var(--text-1);
}
.kbsw-item.on {
  background: var(--brand-50);
  color: var(--brand-500);
}
.kbsw-item-label {
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.kbswpop-enter-active,
.kbswpop-leave-active {
  transition: opacity 0.15s ease, transform 0.15s ease;
}
.kbswpop-enter-from,
.kbswpop-leave-to {
  opacity: 0;
  transform: translateY(-4px) scale(0.98);
}
</style>
