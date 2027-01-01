<script setup lang="ts">
import { computed, inject, onBeforeUnmount, ref, watch } from 'vue'
import { Flame, Globe, RotateCcw } from '@lucide/vue'
import { useStore } from '../stores/workbench'
import type { Resource } from '../api/tauri'
import { iconSrc, accentOf, useResourceIcon } from '../composables/useResourceIcon'
import { useSudaDrag } from '../composables/useSudaDrag'
import { useSudaContextMenu } from '../composables/useSudaContextMenu'
import { sortRecent } from '../utils/recentOrder'
import ContextMenu from './ContextMenu.vue'
import SudaFormDialog, { type ResourceFormPayload } from './SudaFormDialog.vue'

// 标题可由工作台自定义布局覆盖：title = 自定义文案，hideTitle = 关闭标题行
defineProps<{ title?: string; hideTitle?: boolean }>()

const emit = defineEmits<{ (e: 'goSuda'): void }>()

const store = useStore()
const showToast = inject<(msg: string, action?: { label: string; onClick: () => void }) => void>(
  'showToast',
  () => {},
)

// ---- 尺寸自适应：卡片最小宽 72px、间距 10px，按容器实际宽×高算能放几张就显示几张 ----
// 列数公式与 .rb-body 的 repeat(auto-fill, minmax(72px, 1fr)) 一致（auto-fill 按 min 计数），
// 富余宽度由 1fr 均摊进每张卡——任意窗口宽度下整行铺满，不再固定 72px 除不尽留行尾空格；
// 窄格（如 3×1）只显示一行几个；格子加高变宽后自动换行、按行数多显示（3×3 = 3 列 × 3 行）
const CHIP_W = 72
const CHIP_H = 80
const GAP = 10
const bodyRef = ref<HTMLElement | null>(null)
const visibleCount = ref(10)
let resizeObserver: ResizeObserver | null = null

function recomputeVisible() {
  const el = bodyRef.value
  if (!el) return
  const w = el.clientWidth
  const h = el.clientHeight
  if (w <= 0) return
  const cols = Math.max(1, Math.floor((w + GAP) / (CHIP_W + GAP)))
  // 高度还没量到（首帧）时先按一行算，下一帧 ResizeObserver 会纠正
  const rows = h > 0 ? Math.max(1, Math.floor((h + GAP) / (CHIP_H + GAP))) : 1
  visibleCount.value = cols * rows
}

watch(bodyRef, (el) => {
  resizeObserver?.disconnect()
  if (el) {
    resizeObserver = new ResizeObserver(recomputeVisible)
    resizeObserver.observe(el)
  }
  recomputeVisible()
})
onBeforeUnmount(() => {
  resizeObserver?.disconnect()
  resizeObserver = null
})

/** 完整有序列表（口径唯一实现在 utils/recentOrder.ts，缩印预览共用）：
 *  未拖过 = 按启动时间倒序；拖过 = 手动序固定，之后新启动的插到最前 */
const recentAll = computed<Resource[]>(() =>
  sortRecent(
    store.state.resources,
    store.state.config.recent_manual_order,
    store.state.config.recent_manual_at,
  ),
)
const recent = computed<Resource[]>(() => recentAll.value.slice(0, visibleCount.value))
/** 拖过之后才显示「恢复自动排序」入口 */
const manualSorted = computed(() => store.state.config.recent_manual_order.length > 0)

// ---- 拖拽排序（复用速达页的 useSudaDrag 指针实现；2026-12-16）----
// items 传的是当前可见的 recent：拖拽只能调整看得见的那几个，reorder 收到的也是可见项新顺序
const { draggingId, dragOffset, dragOrigin, dropBeforeId, dropAtEnd, onCardPointerDown, swallowClick } =
  useSudaDrag({
    gridRef: bodyRef,
    items: recent,
    enabled: () => recent.value.length > 1,
    reorder: (ids) => {
      void store.setRecentManualOrder(ids).catch((e) => showToast(`保存排序失败：${String(e)}`))
    },
    cardSelector: '.rb-card',
  })

/** 被拖卡片跟手飞行的位移：拖拽中卡片 absolute，先平移回原位再叠加指针位移 */
function dragStyleOf(r: Resource) {
  if (draggingId.value !== r.id) return {}
  const x = dragOrigin.value.x + dragOffset.value.x
  const y = dragOrigin.value.y + dragOffset.value.y
  return { translate: `${x}px ${y}px` }
}

async function onResetOrder() {
  try {
    await store.resetRecentManualOrder()
    showToast('已恢复按最近使用排序')
  } catch (e) {
    showToast(`恢复排序失败：${String(e)}`)
  }
}

// ---- 图标渲染（与 Suda 共用 useResourceIcon，保证一致） ----
const { onIconError, showImageIcon, showWebFallbackIcon, iconText, fileIconOf, accentFor } =
  useResourceIcon()

// ---- 右键菜单 + 「编辑」表单：与速达页 / 自定义速达卡片同一份实现（useSudaContextMenu），
//      点击启动也走它返回的 openResource（应用已卸载时 toast 直接给「删除」出口，不再只提示去速达页）。
//      删除 / 编辑后 recent 是 computed，列表自动跟随 ----
const formVisible = ref(false)
const editing = ref<Resource | null>(null)
const { menu, openResourceMenu, openResource } = useSudaContextMenu({
  onEdit: (r) => {
    editing.value = r
    formVisible.value = true
  },
})

function onItemContext(e: MouseEvent, r: Resource) {
  // 条目自带资源菜单，截断冒泡：否则工作台容器的「自定义布局」右键菜单会一起弹出、两层叠着
  e.stopPropagation()
  void openResourceMenu(e, r)
}

/** 表单提交：这里只有右键「编辑」一个入口，弹窗 editing 非空、载荷必带 id；保存成功才关窗 */
async function onFormSubmit(payload: ResourceFormPayload) {
  try {
    if (payload.id != null) {
      await store.editResource({ ...payload, id: payload.id })
      showToast(`已更新「${payload.name}」`)
    }
    formVisible.value = false
  } catch (e) {
    showToast(`保存「${payload.name}」失败：${e instanceof Error ? e.message : String(e)}`)
  }
}

function onCardClick(r: Resource) {
  // 拎起过的那次 click 要吞掉，否则「想拖动排序，结果打开了程序」
  if (swallowClick()) return
  void openResource(r)
}
</script>

<template>
  <section class="card recent-bar" :aria-label="title ?? '最近使用'">
    <!-- 关闭标题且从未拖过时整条不渲染：hd-float 自带 padding + 实心底 + 阴影，空 header 悬浮在
         右上角，hover 会显形一枚空白胶囊；拖过之后才需要它承载「恢复自动排序」按钮 -->
    <header v-if="!hideTitle || manualSorted" class="rb-header" :class="{ 'hd-float': hideTitle }">
      <h3 v-if="!hideTitle" class="rb-title">
        <Flame :size="14" :stroke-width="2" aria-hidden="true" />
        <span>{{ title ?? '最近使用' }}</span>
      </h3>
      <button
        v-if="manualSorted"
        class="rb-reset"
        type="button"
        title="恢复按最近使用排序"
        aria-label="恢复按最近使用排序"
        @click="onResetOrder"
      >
        <RotateCcw :size="13" :stroke-width="2" aria-hidden="true" />
      </button>
    </header>

    <div v-if="recent.length" ref="bodyRef" class="rb-body">
      <template v-for="r in recent" :key="r.id">
        <div v-if="dropBeforeId === r.id" class="rb-drop-slot" aria-hidden="true" />
        <!-- 卡片是 div[role=button]（useSudaDrag 不在 <button> 上起拖）；图标 <img> 禁拖，
             防原生拖拽被 Tauri 拦截（与速达页同款） -->
        <div
          class="rb-card"
          :class="{ 'is-dragging': draggingId === r.id }"
          :data-id="r.id"
          role="button"
          tabindex="0"
          :title="`启动「${r.name}」`"
          :style="dragStyleOf(r)"
          @click="onCardClick(r)"
          @pointerdown="onCardPointerDown(r, $event)"
          @contextmenu="onItemContext($event, r)"
          @dragstart.prevent
          @keydown.enter="openResource(r)"
          @keydown.space.prevent="openResource(r)"
        >
          <span
            class="rb-icon"
            :style="showImageIcon(r) ? {} : { background: accentFor(r).soft }"
          >
            <img
              v-if="showImageIcon(r)"
              class="rb-img"
              :src="iconSrc(r.icon!)"
              alt=""
              draggable="false"
              @error="onIconError(r)"
            />
            <Globe
              v-else-if="showWebFallbackIcon(r)"
              :size="24"
              :stroke-width="1.7"
              :style="{ color: 'var(--c-green-ink)' }"
            />
            <component
              v-else-if="r.kind === 'file'"
              :is="fileIconOf(r)"
              :size="24"
              :stroke-width="1.7"
              :style="{ color: accentFor(r).strong }"
            />
            <span v-else :style="{ color: accentOf(r.name).text }">{{ iconText(r) }}</span>
          </span>
          <span class="rb-name">{{ r.name }}</span>
        </div>
      </template>
      <div v-if="dropAtEnd" class="rb-drop-slot" aria-hidden="true" />
    </div>

    <div v-else class="rb-empty">
      <p class="rb-empty-text">暂无最近使用</p>
      <button class="ghost-btn rb-empty-btn" type="button" @click="emit('goSuda')">
        去速达添加
      </button>
    </div>

    <!-- 右键菜单：与速达页资源卡片同一份（ContextMenu 自带视口钳制与点击外部/Esc 关闭） -->
    <ContextMenu
      :visible="menu.visible"
      :x="menu.x"
      :y="menu.y"
      :items="menu.items"
      @close="menu.visible = false"
    />
    <!-- 右键「编辑」的资源表单弹窗（仅编辑态） -->
    <SudaFormDialog
      :visible="formVisible"
      :editing="editing"
      :prefill="null"
      @close="formVisible = false"
      @submit="onFormSubmit"
    />
  </section>
</template>

<style scoped>
.recent-bar {
  display: flex;
  flex-direction: column;
  padding: 12px;
  min-height: 0;
}
.rb-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  min-height: 26px;
  margin-bottom: 8px;
}
/* 关闭标题：表头整条不占位，「恢复自动排序」按钮由全局 .hd-float 悬浮在卡片右上角（见 style.css） */
.rb-header.hd-float {
  margin-bottom: 0;
}
.rb-title {
  display: flex;
  align-items: center;
  gap: 6px;
  font-size: 0.8125rem;
  font-weight: 600;
  color: var(--text-1);
  letter-spacing: -0.01em;
  margin: 0;
  min-width: 0;
}
.rb-title :deep(svg) {
  color: var(--brand-500);
}
.rb-reset {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 26px;
  height: 26px;
  flex: none;
  border: none;
  border-radius: var(--radius-sm);
  background: transparent;
  color: var(--text-3);
  cursor: pointer;
  transition: background 0.18s, color 0.18s;
}
.rb-reset:hover {
  background: var(--bg-card-soft);
  color: var(--brand-500);
}
.rb-body {
  flex: 1;
  min-height: 0;
  /* auto-fill 按 minmax 下限 72px 计列数（与上方 JS 公式一致），富余宽度经 1fr 均摊进每卡，
     任意容器宽下整行铺满；行高固定 80px 与 recomputeVisible 的行数口径一致 */
  display: grid;
  grid-template-columns: repeat(auto-fill, minmax(72px, 1fr));
  grid-auto-rows: 80px;
  gap: 10px;
  /* 格子放不下时滚动兜底，而不是把换行后的图标静默裁掉 */
  overflow-y: auto;
  overscroll-behavior: contain;
  padding-bottom: 2px;
  /* 被拖卡片拖拽期间 position:absolute，这里当它的定位上下文 */
  position: relative;
}
.rb-card {
  min-width: 0;
  display: flex;
  flex-direction: column;
  align-items: center;
  gap: 6px;
  padding: 8px 4px;
  border-radius: var(--radius-md);
  cursor: pointer;
  transition: background 0.15s, transform 0.15s;
}
.rb-card:hover {
  background: var(--bg-card-soft);
  transform: translateY(-1px);
}
/* 拖拽排序（与速达页 .suda-card.is-dragging 同款）：脱离文档流跟手飞行，腾出的格子由
   .rb-drop-slot 补上、网格项数恒为 N；浮起放大与阴影走短过渡，位移走独立 translate 属性即时跟手 */
.rb-card.is-dragging {
  position: absolute;
  top: 0;
  left: 0;
  transition: scale 0.12s ease-out, box-shadow 0.12s ease-out;
  scale: 1.04;
  z-index: 60;
  cursor: grabbing;
  /* 飞行时给实心底：卡片常态透明，叠在别的卡片上会糊成一片 */
  background: var(--bg-card-solid);
  box-shadow: var(--shadow-dock);
}
.rb-card.is-dragging:hover {
  /* 拖拽中不再叠加 hover 的上浮位移，位置完全由指针决定 */
  transform: none;
}
.rb-drop-slot {
  border: 2px dashed var(--brand-500);
  border-radius: var(--radius-md);
  background: color-mix(in srgb, var(--brand-500) 6%, transparent);
}
.rb-icon {
  width: 42px;
  height: 42px;
  border-radius: 12px;
  display: flex;
  align-items: center;
  justify-content: center;
  font-size: 1.0625rem;
  font-weight: 700;
  flex-shrink: 0;
}
.rb-img {
  width: 42px;
  height: 42px;
  border-radius: 12px;
  object-fit: contain;
}
.rb-name {
  max-width: 100%;
  font-size: 0.6875rem;
  font-weight: 500;
  color: var(--text-2);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.rb-empty {
  flex: 1;
  display: flex;
  align-items: center;
  justify-content: center;
  gap: 12px;
}
.rb-empty-text {
  margin: 0;
  font-size: 0.75rem;
  color: var(--text-3);
}
.rb-empty-btn {
  padding: 6px 14px;
}
</style>
