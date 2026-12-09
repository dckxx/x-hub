<script setup lang="ts">
import { computed, inject, ref, watch } from 'vue'
import { Boxes, PanelTopClose, Pin, Settings2 } from 'lucide-vue-next'
import { useStore } from '../stores/workbench'

const props = defineProps<{ onOpenManage?: () => void; title?: string; hideTitle?: boolean }>()

const store = useStore()

/** store.state 是 readonly() 深只读代理（嵌套 tags 也只读），只读场景用结构类型接收 */
type SnippetRO = {
  readonly id: number
  readonly title: string
  readonly content: string
  readonly tags?: readonly string[]
  readonly is_pinned: boolean
}
const showToast = inject<(msg: string, action?: { label: string; onClick: () => void }) => void>(
  'showToast',
  () => {},
)

const snippets = () => store.state.snippets

// ---- 顶部标签筛选（与提示词管理弹窗、待办/速记视图同一套口径） ----
/** 选中的标签（空 = 不过滤）；多选 OR：任一命中即显示。
 *  卡片是常驻的，标签集合直接从快照派生——不必额外拉命令，
 *  「有标签才显示筛选行」也天然跟着新建/删除自动出现与消失 */
const tagFilter = ref<string[]>([])

/** 卡片里出现过的标签（按首次出现顺序，即列表自身顺序） */
const allTags = computed(() => {
  const out: string[] = []
  for (const s of store.state.snippets) {
    for (const t of s.tags ?? []) if (!out.includes(t)) out.push(t)
  }
  return out
})

/** 每个标签挂几条（chip 计数 = 点它会筛出多少条） */
const tagCounts = computed(() => {
  const map = new Map<string, number>()
  for (const s of store.state.snippets) {
    for (const t of s.tags ?? []) map.set(t, (map.get(t) ?? 0) + 1)
  }
  return map
})

const visibleSnippets = computed(() => {
  const want = tagFilter.value
  if (!want.length) return store.state.snippets
  return store.state.snippets.filter((s) => (s.tags ?? []).some((t) => want.includes(t)))
})

/** 标签被全部删除后（含删除/撤销路径）留下的失效选中项：清掉，否则会一直筛出空列表 */
function pruneFilter() {
  if (!tagFilter.value.length) return
  const alive = allTags.value
  const next = tagFilter.value.filter((t) => alive.includes(t))
  if (next.length !== tagFilter.value.length) tagFilter.value = next
}
// 快照变化时收敛选中项（标签随提示词一起增删，别留死引用）。
// 不放进 toggleTagFilter：刚点的标签必然还在集合里，剪了纯属空转
watch(allTags, pruneFilter)

function toggleTagFilter(name: string) {
  const i = tagFilter.value.indexOf(name)
  if (i >= 0) tagFilter.value.splice(i, 1)
  else tagFilter.value.push(name)
}

async function copyText(text: string): Promise<boolean> {
  try {
    await navigator.clipboard.writeText(text)
    return true
  } catch {
    // 剪贴板 API 不可用时回退隐藏 textarea + execCommand
    const ta = document.createElement('textarea')
    ta.value = text
    ta.style.position = 'fixed'
    ta.style.opacity = '0'
    document.body.appendChild(ta)
    ta.select()
    let ok = false
    try {
      ok = document.execCommand('copy')
    } catch {
      ok = false
    }
    document.body.removeChild(ta)
    return ok
  }
}

async function onCopy(s: SnippetRO) {
  const ok = await copyText(s.content)
  if (!ok) {
    showToast('复制失败')
    return
  }
  try {
    await store.recordSnippetCopy(s.id)
  } catch {
    // 计数失败不阻塞复制反馈
  }
  showToast('已复制')
}
</script>

<template>
  <section class="card prompt-box" :aria-label="title ?? '提示词百宝箱'">
    <header class="pb-header" :class="{ 'hd-float': hideTitle }">
      <h3 v-if="!hideTitle" class="pb-title">
        <Boxes :size="14" :stroke-width="2" aria-hidden="true" />
        <span>{{ title ?? '提示词' }}</span>
      </h3>
      <button
        class="pb-more pb-push"
        type="button"
        :title="'管理提示词'"
        :aria-label="'管理提示词'"
        @click="props.onOpenManage?.()"
      >
        <Settings2 :size="14" :stroke-width="2" aria-hidden="true" />
      </button>
      <button
        class="pb-more"
        type="button"
        :title="'提示词浮窗'"
        :aria-label="'提示词浮窗'"
        @click="store.togglePromptFloat()"
      >
        <PanelTopClose :size="14" :stroke-width="2" aria-hidden="true" />
      </button>
    </header>

    <!-- 标签筛选行：卡片里有标签才出现；多选 OR，chip 带计数。
         紧贴列表上方，与待办卡片/待办视图同一位置语言 -->
    <div v-if="allTags.length" class="pb-tagbar">
      <button
        v-for="t in allTags"
        :key="t"
        type="button"
        class="pb-tag-chip"
        :class="{ on: tagFilter.includes(t) }"
        :title="`按「${t}」筛选（再点取消）`"
        @click="toggleTagFilter(t)"
      >
        {{ t }}<span class="cnt">{{ tagCounts.get(t) ?? 0 }}</span>
      </button>
      <button
        v-if="tagFilter.length"
        type="button"
        class="pb-tag-clear"
        title="清除标签筛选"
        @click="tagFilter = []"
      >
        清除
      </button>
    </div>

    <div v-if="visibleSnippets.length > 0" class="pb-body">
      <button
        v-for="s in visibleSnippets"
        :key="s.id"
        class="pb-row"
        type="button"
        :title="'点击复制：' + s.title"
        @click="onCopy(s)"
      >
        <span class="pb-row-main">
          <span class="pb-row-title">
            <span class="pb-row-title-text" :title="s.title">{{ s.title }}</span>
            <Pin
              v-if="s.is_pinned"
              class="pb-row-pin"
              :size="12"
              :stroke-width="2"
              aria-label="已置顶"
            />
          </span>
          <span class="pb-row-preview" :title="s.content">{{ s.content }}</span>
        </span>
        <!-- 类型标签：靠右竖排（最多显示 2 个 + 「+N」）。卡片窄，横排会把标题挤没 -->
        <span v-if="s.tags?.length" class="pb-row-tags" :title="s.tags.join(' · ')">
          <span v-for="t in s.tags.slice(0, 2)" :key="t" class="pb-tag">{{ t }}</span>
          <span v-if="s.tags.length > 2" class="pb-tag pb-tag-more">+{{ s.tags.length - 2 }}</span>
        </span>
      </button>
    </div>

    <!-- 筛选筛空：与真·无数据分开说，否则用户会以为提示词丢了 -->
    <div v-else-if="snippets().length > 0" class="pb-empty">
      <p class="pb-empty-title">没有符合所选标签的提示词</p>
      <button class="ghost-btn" type="button" @click="tagFilter = []">清除筛选</button>
    </div>

    <div v-else class="pb-empty">
      <p class="pb-empty-title">暂无提示词</p>
      <p class="pb-empty-sub">常用的提示词片段都在这里</p>
      <button class="ghost-btn" type="button" @click="props.onOpenManage?.()">
        添加第一条
      </button>
    </div>
  </section>
</template>

<style scoped>
.prompt-box {
  height: 100%;
  display: flex;
  flex-direction: column;
  padding: 12px;
  min-height: 0;
  /* 提示词模块字号：全局基准 × 模块系数 */
  font-size: calc(1rem * var(--fs-prompt, 1));
}
.pb-header {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: 8px;
  margin-bottom: 8px;
}
/* 关闭标题：表头整条不占位，动作按钮由全局 .hd-float 悬浮在卡片右上角（见 style.css） */
.pb-title {
  display: flex;
  align-items: center;
  gap: 6px;
  font-size: 0.8125em;
  font-weight: 600;
  color: var(--text-1);
  letter-spacing: -0.01em;
  margin: 0;
}
.pb-title :deep(svg) {
  color: var(--brand-500);
}
.pb-more {
  display: inline-flex;
  align-items: center;
  justify-content: center;
  width: 28px;
  height: 28px;
  border: none;
  background: transparent;
  border-radius: var(--radius-sm);
  color: var(--text-3);
  cursor: pointer;
  transition: color 0.18s, background 0.18s;
}
.pb-more:hover {
  color: var(--brand-500);
  background: var(--brand-50);
}
.pb-push {
  margin-left: auto;
}
.pb-body {
  flex: 1;
  min-height: 0;
  overflow-y: auto;
  display: flex;
  flex-direction: column;
  gap: 6px;
  margin: 0 -4px;
  padding: 0 4px;
}
/* 标签筛选行：横向 chips（卡片矮，单行横向省高度），多选 OR + 计数 */
.pb-tagbar {
  display: flex;
  align-items: center;
  flex-wrap: wrap;
  gap: 5px;
  padding: 0 0 8px;
  margin-bottom: 2px;
  border-bottom: 1px solid var(--border-soft);
  flex-shrink: 0;
}
.pb-tag-chip {
  display: inline-flex;
  align-items: center;
  gap: 3px;
  padding: 1px 7px;
  font-size: 0.6875em;
  font-family: inherit;
  border: 1px solid var(--border-soft);
  border-radius: var(--radius-pill);
  background: var(--bg-card-soft);
  color: var(--text-3);
  cursor: pointer;
  transition: border-color 0.18s, color 0.18s, background 0.18s;
}
.pb-tag-chip:hover {
  border-color: var(--border-strong);
  color: var(--text-1);
}
.pb-tag-chip.on {
  border-color: var(--brand-500);
  background: var(--brand-50);
  color: var(--brand-500);
  font-weight: 600;
}
.pb-tag-chip .cnt {
  font-size: 0.6em;
  font-weight: 600;
  color: var(--text-4);
  background: var(--bg-page);
  border-radius: var(--radius-pill);
  padding: 0 4px;
  line-height: 1.3;
}
.pb-tag-chip.on .cnt {
  color: var(--brand-500);
}
.pb-tag-clear {
  border: none;
  background: transparent;
  padding: 1px 6px;
  font-size: 0.6875em;
  color: var(--brand-500);
  border-radius: var(--radius-pill);
  cursor: pointer;
  font-family: inherit;
}
.pb-tag-clear:hover {
  background: var(--brand-50);
}
.pb-row {
  display: flex;
  flex-direction: row;
  align-items: center;
  gap: 8px;
  padding: 8px 10px;
  border: none;
  border-radius: var(--radius-sm);
  background: transparent;
  text-align: left;
  font-family: inherit;
  cursor: pointer;
  transition: background 0.18s;
}
/* 行主体（标题 + 预览）：弹性占满，标签列在右侧不吃空间 */
.pb-row-main {
  flex: 1;
  min-width: 0;
  display: flex;
  flex-direction: column;
  gap: 2px;
}
/* 类型标签列：最多两个 + 计数，竖排；卡片窄时优先保标题（max-width 限制） */
.pb-row-tags {
  flex-shrink: 0;
  display: flex;
  flex-direction: column;
  align-items: flex-end;
  gap: 2px;
  max-width: 34%;
}
.pb-tag {
  max-width: 100%;
  padding: 0 6px;
  font-size: 0.625em;
  line-height: 15px;
  color: var(--text-3);
  background: var(--bg-card-soft);
  border-radius: var(--radius-pill);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.pb-tag-more {
  color: var(--text-4);
}
.pb-row:hover {
  background: var(--bg-card-soft);
}
.pb-row:active {
  transform: scale(0.99);
}
.pb-row-title {
  display: flex;
  align-items: center;
  gap: 5px;
  min-width: 0;
}
.pb-row-title-text {
  font-size: 0.8125em;
  font-weight: 600;
  color: var(--text-1);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.pb-row-pin {
  flex-shrink: 0;
  color: var(--brand-500);
}
.pb-row-preview {
  font-size: 0.75em;
  color: var(--text-3);
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
}
.pb-empty {
  flex: 1;
  display: flex;
  flex-direction: column;
  align-items: center;
  justify-content: center;
  gap: 6px;
  text-align: center;
}
.pb-empty-title {
  margin: 0;
  font-size: 0.8125em;
  font-weight: 600;
  color: var(--text-2);
}
.pb-empty-sub {
  margin: 0 0 6px;
  font-size: 0.6875em;
  color: var(--text-4);
}
</style>
