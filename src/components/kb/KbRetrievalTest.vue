<script setup lang="ts">
// 检索测试 / 召回测试（知识库页头入口）：与 kb_search 共用同一套检索函数，
// 不调用生成模型、不花 AI 额度，也不做 query 改写。用于看单条召回与调参。
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { Loader2, Search, X } from '@lucide/vue'
import AppSelect from '../AppSelect.vue'
import { useFocusTrap } from '../../composables/useFocusTrap'
import { isTauri, tauriApi, type KbCollection, type KbSearchHit, type KbSearchOutcome, type KbScope } from '../../api/tauri'

const props = defineProps<{ collections: KbCollection[]; defaultCollectionId?: number | null }>()
const emit = defineEmits<{
  (e: 'close'): void
  (e: 'open-doc', documentId: number, chunkId: number): void
}>()

const container = ref<HTMLElement | null>(null)
const inputRef = ref<HTMLInputElement | null>(null)
const openRef = ref(true)
useFocusTrap(openRef, container, inputRef)

const query = ref('')
const keywords = ref('')
const scopeValue = ref<string>(props.defaultCollectionId ? `c:${props.defaultCollectionId}` : 'all')
const limitValue = ref('8')
const limitOptions = [
  { value: '5', label: '5 个片段', group: '' },
  { value: '8', label: '8 个片段', group: '' },
  { value: '12', label: '12 个片段', group: '' },
]
const scopeOptions = computed(() => [
  { value: 'all', label: '全部资料', group: '' },
  ...props.collections.map((c) => ({ value: `c:${c.id}`, label: `集合：《${c.name}》`, group: '集合' })),
])
// 弹窗打开期间选中的集合被删除：回退到「全部资料」，不能用已删集合的 id 继续检索
watch(
  () => props.collections,
  (list) => {
    if (!scopeValue.value.startsWith('c:')) return
    const id = Number(scopeValue.value.slice(2))
    if (!list.some((c) => c.id === id)) scopeValue.value = 'all'
  },
  { deep: true },
)
const loading = ref(false)
const error = ref('')
const outcome = ref<KbSearchOutcome | null>(null)

const rerankLabel = computed(() => {
  if (!outcome.value) return ''
  if (outcome.value.rerank === 'applied') return '已重排'
  if (outcome.value.rerank === 'failed') return '失败（已回退融合排序）'
  return '未配置 / 跳过'
})
const modeLabel = computed(() => (outcome.value?.mode === 'hybrid' ? '关键词 + 向量' : '关键词检索'))
const degradedText = computed(() =>
  (outcome.value?.degraded ?? [])
    .map((d) =>
      d.startsWith('embedding_failed')
        ? `Embedding 调用失败，已回退关键词：${d.slice('embedding_failed:'.length).trim()}`
        : d.startsWith('rerank_failed')
          ? `Rerank 调用失败，已回退融合排序：${d.slice('rerank_failed:'.length).trim()}`
          : d === 'no_vectors'
            ? '当前范围没有可用的向量（未向量化或模型不匹配），本次只走关键词分支'
            : d,
    )
    .filter(Boolean),
)

function parseKeywords(raw: string): string[] {
  return raw
    .split(/[\s,，、;；]+/)
    .map((s) => s.trim())
    .filter(Boolean)
    .slice(0, 8)
}

function scopeToPayload(): KbScope {
  if (scopeValue.value.startsWith('c:')) return { kind: 'collection', id: Number(scopeValue.value.slice(2)) }
  return { kind: 'all' }
}

async function run() {
  const q = query.value.trim()
  if (!q) {
    error.value = '请输入一个测试问题'
    return
  }
  if (!isTauri()) {
    error.value = '仅桌面端可用'
    return
  }
  if (loading.value) return
  loading.value = true
  error.value = ''
  outcome.value = null
  try {
    const kws = parseKeywords(keywords.value)
    outcome.value = await tauriApi.kbDebugSearch({
      query: q,
      queries: kws.length ? kws : null,
      scope: scopeToPayload(),
      limit: Number(limitValue.value) || 8,
    })
  } catch (e) {
    error.value = String(e)
    outcome.value = null
  } finally {
    loading.value = false
  }
}

function fmt(n: number | null | undefined, digits = 3): string {
  if (n === null || n === undefined || Number.isNaN(n)) return '—'
  return Number(n).toFixed(digits)
}

function typeLabel(h: KbSearchHit): string {
  if (h.sourceKind === 'url') return '网页'
  if (h.sourceKind === 'note') return '速记'
  return h.ext ? h.ext.toUpperCase() : '文件'
}

function locLabel(h: KbSearchHit): string {
  const parts: string[] = []
  if (h.page != null) parts.push(`第 ${h.page} 页`)
  if (h.heading) parts.push(h.heading)
  return parts.join(' · ')
}

function onOpenDoc(h: KbSearchHit) {
  emit('open-doc', h.documentId, h.chunkId)
  emit('close')
}

function onKeydown(e: KeyboardEvent) {
  if (e.key === 'Escape') {
    e.stopPropagation()
    emit('close')
  }
}
onMounted(() => {
  nextTick(() => inputRef.value?.focus())
  window.addEventListener('keydown', onKeydown, true)
})
onBeforeUnmount(() => window.removeEventListener('keydown', onKeydown, true))
</script>

<template>
  <Teleport to="body">
    <div class="kbt-mask" @mousedown.self="emit('close')">
      <div ref="container" class="kbt-modal" role="dialog" aria-modal="true" aria-label="知识库检索测试">
        <header class="kbt-head">
          <div>
            <h2>检索测试</h2>
            <p>与 AI 助手的 kb_search 走同一套检索；不调用生成模型、不花 AI 额度。</p>
          </div>
          <button type="button" class="kbt-close" aria-label="关闭检索测试" @click="emit('close')">
            <X :size="17" />
          </button>
        </header>

        <section class="kbt-form">
          <label class="kbt-question">
            <span>测试问题（用于语义检索 / 展示）</span>
            <div class="kbt-input-wrap">
              <Search :size="14" aria-hidden="true" />
              <input
                ref="inputRef"
                v-model="query"
                type="text"
                placeholder="如：我们为什么把定价改成年付？"
                aria-label="测试问题"
                @keydown.enter.prevent="run"
              />
            </div>
          </label>
          <label class="kbt-keywords">
            <span>关键词（可选，逗号或空格分隔；不填则用测试问题本身）</span>
            <input
              v-model="keywords"
              class="field-input"
              type="text"
              placeholder="如：年付，年度订阅，会员续费（关键词模式下建议填）"
              aria-label="关键词"
              @keydown.enter.prevent="run"
            />
          </label>
          <div class="kbt-options">
            <div>
              <span>范围</span>
              <AppSelect
                :model-value="scopeValue"
                :options="scopeOptions"
                :menu-min-width="220"
                :disabled="loading"
                aria-label="检索测试范围"
                @update:model-value="(v: string) => (scopeValue = v)"
              />
            </div>
            <div>
              <span>返回数量</span>
              <AppSelect
                fit-options
                :model-value="limitValue"
                :options="limitOptions"
                :disabled="loading"
                aria-label="返回片段数"
                @update:model-value="(v: string) => (limitValue = v)"
              />
            </div>
            <button type="button" class="kbt-run" :disabled="loading" @click="run">
              <Loader2 v-if="loading" :size="14" class="kbt-spin" />
              检索
            </button>
          </div>
        </section>

        <div v-if="error" class="kbt-error" role="alert">{{ error }}</div>

        <section v-if="outcome" class="kbt-results" aria-live="polite">
          <div class="kbt-summary">
            <span class="kbt-chip mode">{{ modeLabel }}</span>
            <span class="kbt-chip" :class="outcome.rerank === 'applied' ? 'ok' : outcome.rerank === 'failed' ? 'bad' : ''">
              Rerank：{{ rerankLabel }}
            </span>
            <span class="kbt-chip">范围 {{ outcome.scopeLabel }}（{{ outcome.scopeTotalDocs }} 份）</span>
            <span class="kbt-chip">命中 {{ outcome.hitDocs }} 份 / 返回 {{ outcome.hits.length }} 个片段</span>
            <span class="kbt-chip">候选 {{ outcome.candidateCount }}</span>
            <span class="kbt-chip">向量候选 {{ outcome.vectorCandidates }}</span>
            <span class="kbt-chip">{{ outcome.elapsedMs }} ms</span>
          </div>
          <div v-if="degradedText.length" class="kbt-degraded">
            <div v-for="(d, i) in degradedText" :key="i">⚠ {{ d }}</div>
          </div>
          <div v-if="outcome.queries.length" class="kbt-queried">
            本次关键词：<code v-for="(q, i) in outcome.queries" :key="i">{{ q }}{{ i < outcome.queries.length - 1 ? ' · ' : '' }}</code>
          </div>
          <div v-if="!outcome.hits.length" class="kbt-empty">
            没有命中片段。可以检查：关键词是否太具体 / 范围是否正确 / 文档是否已索引（关键词模式先用 2–4 字短语更稳）。
          </div>
          <ol v-else class="kbt-list">
            <li v-for="(h, i) in outcome.hits" :key="h.chunkId" class="kbt-hit">
              <div class="kbt-rank">{{ String(i + 1).padStart(2, '0') }}</div>
              <div class="kbt-hit-body">
                <button type="button" class="kbt-hit-head" title="打开这份资料的对应片段" @click="onOpenDoc(h)">
                  <span class="kbt-hit-title">《{{ h.title }}》</span>
                  <span class="kbt-hit-meta">{{ typeLabel(h) }}<template v-if="locLabel(h)"> · {{ locLabel(h) }}</template></span>
                </button>
                <div class="kbt-scores">
                  <span class="final">最终分 <b>{{ fmt(h.score) }}</b></span>
                  <span>关键词 <b>{{ fmt(h.keywordScore) }}</b><i v-if="h.keywordRrf">（RRF {{ fmt(h.keywordRrf, 4) }}）</i></span>
                  <span>向量 <b>{{ fmt(h.vectorScore) }}</b><i v-if="h.vectorRank">（第 {{ h.vectorRank }} 名）</i></span>
                  <span>Rerank <b>{{ fmt(h.rerankScore) }}</b></span>
                  <span>总 RRF <b>{{ fmt(h.rrf, 4) }}</b></span>
                  <span class="via">via {{ h.via }}</span>
                </div>
                <p class="kbt-text">{{ h.text }}</p>
                <details v-if="h.context && h.context !== h.text" class="kbt-parent">
                  <summary>父段完整上下文（供模型查看，引用仍指向当前子块 #{{ h.chunkId }}）</summary>
                  <p>{{ h.context }}</p>
                </details>
              </div>
            </li>
          </ol>
        </section>
        <div v-else-if="!loading && !error" class="kbt-idle">
          <p>提示：关键词模式对「同义改写 / 口语化」的召回较弱。想验证语义检索，请先在设置 → AI 助手 → 知识库检索里配置并向量化 Embedding；测试问题会作为语义查询。</p>
        </div>
      </div>
    </div>
  </Teleport>
</template>

<style scoped>
.kbt-mask { position: fixed; inset: 0; z-index: 180; background: var(--scrim); display: flex; align-items: flex-start; justify-content: center; padding: 6vh 20px 24px; overflow-y: auto; }
.kbt-modal { width: min(860px, 100%); background: var(--bg-card-solid, var(--bg-card)); -webkit-backdrop-filter: blur(24px) saturate(160%); backdrop-filter: blur(24px) saturate(160%); border: 1px solid var(--border-soft); border-radius: 16px; box-shadow: var(--shadow-card), 0 20px 60px rgba(0,0,0,.18); display: flex; flex-direction: column; overflow: hidden; }
.kbt-head { display: flex; align-items: flex-start; justify-content: space-between; gap: 14px; padding: 18px 20px 12px; border-bottom: 1px solid var(--border-soft); }
.kbt-head h2 { margin: 0; font-size: 16px; font-weight: 650; color: var(--text-1); }
.kbt-head p { margin: 4px 0 0; font-size: 12px; line-height: 1.55; color: var(--text-3); }
.kbt-close { flex: none; width: 30px; height: 30px; border: none; border-radius: 8px; background: transparent; color: var(--text-2); display: inline-flex; align-items: center; justify-content: center; cursor: pointer; }
.kbt-close:hover { background: var(--bg-card-soft); color: var(--text-1); }
.kbt-form { padding: 14px 20px 10px; display: flex; flex-direction: column; gap: 10px; }
.kbt-form span { display: block; font-size: 11.5px; color: var(--text-3); margin-bottom: 4px; }
.kbt-input-wrap { display: flex; align-items: center; gap: 8px; border: 1px solid var(--border-soft); border-radius: 9px; padding: 0 10px; height: 38px; background: var(--input-bg); color: var(--text-3); }
.kbt-input-wrap:focus-within { border-color: var(--brand-500); box-shadow: var(--shadow-focus); }
.kbt-input-wrap input { flex: 1; min-width: 0; border: none; outline: none; background: transparent; color: var(--text-1); font-size: 13px; }
.kbt-options { display: flex; align-items: flex-end; gap: 10px; flex-wrap: wrap; }
.kbt-options > div { min-width: 160px; }
.kbt-run { margin-left: auto; height: 36px; min-width: 94px; padding: 0 18px; border: none; border-radius: 9px; background: var(--brand-500); color: var(--text-on-accent); font-size: 13px; font-weight: 600; cursor: pointer; display: inline-flex; align-items: center; justify-content: center; gap: 6px; }
.kbt-run:hover:not(:disabled) { background: var(--brand-600); }
.kbt-run:disabled { opacity: .55; cursor: default; }
.kbt-spin { animation: kbt-spin 1s linear infinite; }
@keyframes kbt-spin { to { transform: rotate(360deg); } }
.kbt-error { margin: 0 20px 10px; padding: 8px 10px; border-radius: 8px; background: var(--c-red-soft); color: var(--c-red-ink); font-size: 12px; }
.kbt-results { padding: 4px 20px 20px; display: flex; flex-direction: column; gap: 8px; }
.kbt-summary { display: flex; flex-wrap: wrap; gap: 6px; }
.kbt-chip { display: inline-flex; align-items: center; height: 24px; padding: 0 8px; border-radius: 999px; background: var(--bg-card-soft); border: 1px solid var(--border-soft); font-size: 11.5px; color: var(--text-2); }
.kbt-chip.mode { background: var(--brand-50); border-color: var(--brand-glow); color: var(--brand-600); font-weight: 600; }
.kbt-chip.ok { color: var(--c-green-ink); }
.kbt-chip.bad { color: var(--c-red-ink); }
.kbt-degraded { padding: 7px 10px; border-radius: 8px; background: color-mix(in srgb, var(--c-yellow-soft) 26%, transparent); border: 1px dashed var(--c-orange-ink); color: var(--text-1); font-size: 12px; line-height: 1.6; }
.kbt-queried { font-size: 12px; color: var(--text-3); }
.kbt-queried code { font-family: inherit; color: var(--text-2); }
.kbt-empty, .kbt-idle { padding: 14px 20px 20px; font-size: 12px; line-height: 1.65; color: var(--text-3); }
.kbt-idle { padding-top: 8px; }
.kbt-list { list-style: none; margin: 4px 0 0; padding: 0; display: flex; flex-direction: column; gap: 10px; }
.kbt-hit { display: flex; gap: 10px; padding: 11px 12px; border: 1px solid var(--border-soft); border-radius: 10px; background: var(--bg-card-soft); }
.kbt-rank { flex: none; width: 28px; font-size: 12px; font-weight: 700; color: var(--brand-500); font-variant-numeric: tabular-nums; padding-top: 1px; }
.kbt-hit-body { min-width: 0; flex: 1; }
.kbt-hit-head { display: flex; flex-wrap: wrap; align-items: baseline; gap: 6px 10px; border: none; background: transparent; padding: 0; cursor: pointer; text-align: left; color: inherit; }
.kbt-hit-title { font-size: 13px; font-weight: 600; color: var(--text-1); }
.kbt-hit-head:hover .kbt-hit-title { color: var(--brand-500); text-decoration: underline; }
.kbt-hit-meta { font-size: 11.5px; color: var(--text-3); }
.kbt-scores { display: flex; flex-wrap: wrap; gap: 4px 12px; margin-top: 5px; font-size: 11.5px; color: var(--text-3); }
.kbt-scores b { color: var(--text-2); font-variant-numeric: tabular-nums; font-weight: 600; }
.kbt-scores .final b { color: var(--brand-600); }
.kbt-scores i { font-style: normal; opacity: .8; }
.kbt-scores .via { margin-left: auto; opacity: .75; }
.kbt-text { margin: 7px 0 0; white-space: pre-wrap; font-size: 12.5px; line-height: 1.7; color: var(--text-2); }
.kbt-parent { margin-top: 8px; font-size: 12px; color: var(--text-2); }
.kbt-parent summary { cursor: pointer; color: var(--brand-500); }
.kbt-parent p { margin: 6px 0 0; white-space: pre-wrap; line-height: 1.7; color: var(--text-2); }
</style>
