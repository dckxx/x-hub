<script setup lang="ts">
// 知识库检索增强设置（设置 → AI 助手 → 知识库检索）。
// Embedding / Rerank 的 Key 走钥匙串（与聊天模型分开，不进 chat_models、不进模型下拉）；
// 所有写盘都走后端专用命令，save_config 的前端快照不会覆盖这里。
import { computed, inject, onBeforeUnmount, onMounted, ref } from 'vue'
import { listen, type UnlistenFn } from '@tauri-apps/api/event'
import { isTauri, tauriApi, type ChatModelConfig, type EmbeddingSettingsView, type KbEnhancementStatus, type KbVectorStatus, type RerankSettingsView } from '../../api/tauri'
import AppSelect from '../AppSelect.vue'
import ConfirmDialog from '../ConfirmDialog.vue'

const showToast = inject<(msg: string) => void>('showToast', () => {})

interface ConfirmState {
  title: string
  message: string
  hint?: string
  confirmText: string
  tone?: 'default' | 'danger'
  action: () => Promise<void> | void
}
const confirmState = ref<ConfirmState | null>(null)
function askConfirm(st: ConfirmState) {
  confirmState.value = st
}
async function onConfirmYes() {
  const st = confirmState.value
  confirmState.value = null
  if (st) await st.action()
}

// ---- Embedding 表单 ----
const embeddingView = ref<EmbeddingSettingsView | null>(null)
const eProvider = ref('')
const eBase = ref('')
const eModel = ref('')
const eApiKey = ref('')
const eHasKey = ref(false)
const eDim = ref<number | null>(null)
const eBusy = ref(false)
const eTestState = ref<'idle' | 'ok' | 'error'>('idle')
const eTestMsg = ref('')
/** 当前选中的向量模型条目 id（来自供应商模型） */
const eModelId = ref('')

// ---- Rerank 表单 ----
const rerankView = ref<RerankSettingsView | null>(null)
const rProvider = ref('')
const rBase = ref('')
const rModel = ref('')
const rApiKey = ref('')
const rHasKey = ref(false)
const rBusy = ref(false)
const rTestState = ref<'idle' | 'ok' | 'error'>('idle')
const rTestMsg = ref('')
/** 当前选中的重排模型条目 id（来自供应商模型） */
const rModelId = ref('')

// ---- 状态 / 其它设置 ----
const vectorStatus = ref<KbVectorStatus | null>(null)
const enhancement = ref<KbEnhancementStatus | null>(null)
const chatModels = ref<ChatModelConfig[]>([])
const contextEnabled = ref(false)
const contextModel = ref('')
const parentChildEnabled = ref(false)
const busyAction = ref('')

let unlistenKb: UnlistenFn | null = null
let unlistenModels: UnlistenFn | null = null
let refreshTimer: number | undefined

function applyEmbeddingView(v: EmbeddingSettingsView) {
  embeddingView.value = v
  eProvider.value = v.providerName
  eBase.value = v.baseUrl
  eModel.value = v.model
  eHasKey.value = v.hasApiKey
  eDim.value = v.dim
  eApiKey.value = ''
  const norm = (s: string) => s.trim().replace(/\/+$/, '')
  const match = chatModels.value.find(
    (m) =>
      (m.model_type ?? 'chat') === 'embedding' &&
      norm(m.base_url) === norm(v.baseUrl) &&
      (m.model || m.name).trim() === v.model.trim(),
  )
  eModelId.value = match?.id ?? ''
}

function applyRerankView(v: RerankSettingsView) {
  rerankView.value = v
  rProvider.value = v.providerName
  rBase.value = v.baseUrl
  rModel.value = v.model
  rHasKey.value = v.hasApiKey
  rApiKey.value = ''
  const norm = (s: string) => s.trim().replace(/\/+$/, '')
  const match = chatModels.value.find(
    (m) =>
      (m.model_type ?? 'chat') === 'rerank' &&
      norm(m.base_url) === norm(v.baseUrl) &&
      (m.model || m.name).trim() === v.model.trim(),
  )
  rModelId.value = match?.id ?? ''
}

function applyEnhancement(v: KbEnhancementStatus) {
  enhancement.value = v
  contextEnabled.value = v.contextEnabled
  contextModel.value = v.contextModel
  parentChildEnabled.value = v.parentChildEnabled
}

async function loadStatuses() {
  if (!isTauri()) return
  try {
    const [vec, enh] = await Promise.all([tauriApi.kbVectorStatus(), tauriApi.kbEnhancementStatus()])
    vectorStatus.value = vec
    applyEnhancement(enh)
  } catch (e) {
    // 失败保持上一次状态；页面不崩
    console.warn('读取知识库检索状态失败', e)
  }
}

async function loadAll() {
  if (!isTauri()) return
  try {
    const [emb, rr, models] = await Promise.all([
      tauriApi.embeddingSettingsGet(),
      tauriApi.rerankSettingsGet(),
      tauriApi.getChatModels(),
    ])
    chatModels.value = models
    applyEmbeddingView(emb)
    applyRerankView(rr)
  } catch (e) {
    showToast(`读取知识库检索设置失败：${String(e)}`)
  }
  await loadStatuses()
}

/** 供应商模型列表变化（新增 / 修改向量 / 重排模型）后，刷新可选模型下拉并重新匹配当前选中项 */
async function refreshChatModels() {
  if (!isTauri()) return
  try {
    chatModels.value = await tauriApi.getChatModels()
    if (embeddingView.value) applyEmbeddingView(embeddingView.value)
    if (rerankView.value) applyRerankView(rerankView.value)
  } catch {
    // 忽略：下次打开设置会重新加载
  }
}

onMounted(async () => {
  await loadAll()
  if (!isTauri()) return
  // 入库/向量化/生成前缀进度会发 kb-changed：防抖刷新状态卡（不动用户正在编辑的表单）
  unlistenKb = await listen('kb-changed', () => {
    if (refreshTimer) window.clearTimeout(refreshTimer)
    refreshTimer = window.setTimeout(() => void loadStatuses(), 400)
  })
  unlistenModels = await listen('chat-models-changed', () => void refreshChatModels())
})

onBeforeUnmount(() => {
  if (refreshTimer) window.clearTimeout(refreshTimer)
  unlistenKb?.()
  unlistenModels?.()
})

// ---- Embedding 操作 ----
async function testEmbedding() {
  if (eBusy.value) return
  const base = eBase.value.trim()
  const model = eModel.value.trim()
  if (!base || !model) {
    eTestState.value = 'error'
    eTestMsg.value = '请先填写 Base URL 与模型名'
    return
  }
  eBusy.value = true
  eTestState.value = 'idle'
  eTestMsg.value = ''
  try {
    const res = await tauriApi.embeddingTest({
      providerName: eProvider.value,
      baseUrl: base,
      model,
      apiKey: eApiKey.value,
    })
    if (res.ok && res.dim) {
      eDim.value = res.dim
      eTestState.value = 'ok'
      eTestMsg.value = `可用 · 维度 ${res.dim}`
    } else {
      eTestState.value = 'error'
      eTestMsg.value = res.error || '测试失败'
    }
  } catch (e) {
    eTestState.value = 'error'
    eTestMsg.value = String(e)
  } finally {
    eBusy.value = false
  }
}

function saveEmbedding() {
  if (eBusy.value) return
  if (!eBase.value.trim() || !eModel.value.trim()) {
    askConfirm({
      title: '清空 Embedding 模型',
      message: '清空 Embedding 模型配置并停用语义检索？',
      hint: '已入库资料的关键词检索不受影响；已存的向量会保留为待重新向量化状态。',
      confirmText: '清空并停用',
      tone: 'danger',
      action: doSaveEmbedding,
    })
    return
  }
  void doSaveEmbedding()
}

async function doSaveEmbedding() {
  if (eBusy.value) return
  eBusy.value = true
  try {
    const view = await tauriApi.embeddingSettingsSave({
      providerName: eProvider.value.trim(),
      baseUrl: eBase.value.trim(),
      model: eModel.value.trim(),
      apiKey: eApiKey.value.trim(),
      dim: eDim.value,
    })
    applyEmbeddingView(view)
    eTestState.value = eDim.value ? 'ok' : 'idle'
    eTestMsg.value = ''
    await loadStatuses()
    showToast(!view.configured ? 'Embedding 已清空，知识库回到关键词检索' : !view.ready ? '已保存；还需测试连通获取维度才能启用混合检索' : 'Embedding 配置已保存')
  } catch (e) {
    showToast(`保存失败：${String(e)}`)
  } finally {
    eBusy.value = false
  }
}

function clearEmbedding() {
  if (eBusy.value) return
  askConfirm({
    title: '清空 Embedding 配置',
    message: '清空 Embedding 配置与 API Key，并停用语义检索？',
    hint: '已入库资料仍可用关键词检索；旧向量会保留但不再用于检索，按旧模型重新配置后可复用。',
    confirmText: '清空并停用',
    tone: 'danger',
    action: doClearEmbedding,
  })
}

async function doClearEmbedding() {
  if (eBusy.value) return
  eBusy.value = true
  try {
    applyEmbeddingView(await tauriApi.embeddingSettingsClear())
    eTestState.value = 'idle'
    eTestMsg.value = ''
    await loadStatuses()
    showToast('已停用 Embedding，知识库使用关键词检索')
  } catch (e) {
    showToast(`清空失败：${String(e)}`)
  } finally {
    eBusy.value = false
  }
}

const embeddingModelOptions = computed(() => [
  { value: '', label: '未选择', group: '' },
  ...chatModels.value
    .filter((m) => (m.model_type ?? 'chat') === 'embedding')
    .map((m) => ({
      value: m.id,
      label: `${m.provider_name || '供应商'} · ${m.model || m.name}`,
      group: '向量模型',
    })),
])
const rerankModelOptions = computed(() => [
  { value: '', label: '未选择', group: '' },
  ...chatModels.value
    .filter((m) => (m.model_type ?? 'chat') === 'rerank')
    .map((m) => ({
      value: m.id,
      label: `${m.provider_name || '供应商'} · ${m.model || m.name}`,
      group: '重排模型',
    })),
])

/** 选择向量模型（供应商模型条目）：复用其 base_url 与 API Key；切换后需测试连通取维度 */
async function selectEmbeddingModel(modelId: string) {
  if (eBusy.value) return
  if (!modelId) {
    await doClearEmbedding()
    return
  }
  eBusy.value = true
  try {
    const view = await tauriApi.kbSetEmbeddingModel(modelId)
    applyEmbeddingView(view)
    eTestState.value = 'idle'
    eTestMsg.value = view.ready ? '' : '已选择向量模型；请点「测试连通」获取向量维度'
    await loadStatuses()
    showToast(view.ready ? '向量模型已保存' : '已选择向量模型；请测试连通获取向量维度')
  } catch (e) {
    showToast(`选择向量模型失败：${String(e)}`)
  } finally {
    eBusy.value = false
  }
}

/** 选择重排模型（供应商模型条目）：复用其 base_url 与 API Key */
async function selectRerankModel(modelId: string) {
  if (rBusy.value) return
  if (!modelId) {
    await doClearRerank()
    return
  }
  rBusy.value = true
  try {
    const view = await tauriApi.kbSetRerankModel(modelId)
    applyRerankView(view)
    rTestState.value = 'idle'
    rTestMsg.value = ''
    await loadStatuses()
    showToast('重排模型已保存')
  } catch (e) {
    showToast(`选择重排模型失败：${String(e)}`)
  } finally {
    rBusy.value = false
  }
}

async function revectorize() {
  if (busyAction.value) return
  busyAction.value = 'vectors'
  try {
    const n = await tauriApi.kbRevectorizeAll()
    await loadStatuses()
    showToast(n > 0 ? `已为 ${n} 份资料排队重建向量` : '没有需要补建向量的资料')
  } catch (e) {
    showToast(String(e))
  } finally {
    busyAction.value = ''
  }
}

// ---- Rerank 操作 ----
async function testRerank() {
  if (rBusy.value) return
  const base = rBase.value.trim()
  const model = rModel.value.trim()
  if (!base || !model) {
    rTestState.value = 'error'
    rTestMsg.value = '请先填写 Base URL 与模型名'
    return
  }
  rBusy.value = true
  rTestState.value = 'idle'
  rTestMsg.value = ''
  try {
    const res = await tauriApi.rerankTest({
      providerName: rProvider.value,
      baseUrl: base,
      model,
      apiKey: rApiKey.value,
    })
    if (res.ok) {
      rTestState.value = 'ok'
      rTestMsg.value = `可用 · 返回 ${res.count ?? 0} 条`
    } else {
      rTestState.value = 'error'
      rTestMsg.value = res.error || '测试失败'
    }
  } catch (e) {
    rTestState.value = 'error'
    rTestMsg.value = String(e)
  } finally {
    rBusy.value = false
  }
}

async function saveRerank() {
  if (rBusy.value) return
  rBusy.value = true
  try {
    const view = await tauriApi.rerankSettingsSave({
      providerName: rProvider.value.trim(),
      baseUrl: rBase.value.trim(),
      model: rModel.value.trim(),
      apiKey: rApiKey.value.trim(),
    })
    applyRerankView(view)
    await loadStatuses()
    showToast(view.configured ? 'Rerank 配置已保存；未测试连通也可保存，失败会自动回退' : 'Rerank 已清空，检索只按融合排序')
  } catch (e) {
    showToast(`保存失败：${String(e)}`)
  } finally {
    rBusy.value = false
  }
}

function clearRerank() {
  if (rBusy.value) return
  askConfirm({
    title: '清空 Rerank 配置',
    message: '清空 Rerank 配置与 API Key？',
    hint: '检索只按关键词 / 向量融合排序，不影响关键词检索。',
    confirmText: '清空 Rerank',
    tone: 'danger',
    action: doClearRerank,
  })
}

async function doClearRerank() {
  if (rBusy.value) return
  rBusy.value = true
  try {
    applyRerankView(await tauriApi.rerankSettingsClear())
    rTestState.value = 'idle'
    rTestMsg.value = ''
    await loadStatuses()
    showToast('已清空 Rerank 配置')
  } catch (e) {
    showToast(`清空失败：${String(e)}`)
  } finally {
    rBusy.value = false
  }
}

// ---- 上下文前缀 / 父子分块 ----
async function saveEnhancement(patch?: { contextEnabled?: boolean; contextModel?: string; parentChildEnabled?: boolean }) {
  if (busyAction.value) return
  const prev = enhancement.value
  if (patch?.contextEnabled !== undefined) contextEnabled.value = patch.contextEnabled
  if (patch?.contextModel !== undefined) contextModel.value = patch.contextModel
  if (patch?.parentChildEnabled !== undefined) parentChildEnabled.value = patch.parentChildEnabled
  busyAction.value = 'enhancement'
  try {
    const st = await tauriApi.kbEnhancementSettingsSave({
      contextEnabled: contextEnabled.value,
      contextModel: contextModel.value,
      parentChildEnabled: parentChildEnabled.value,
    })
    applyEnhancement(st)
  } catch (e) {
    showToast(`保存失败：${String(e)}`)
    if (prev) applyEnhancement(prev)
  } finally {
    busyAction.value = ''
  }
}

async function generateContexts() {
  if (busyAction.value) return
  busyAction.value = 'context'
  try {
    const n = await tauriApi.kbContextGenerateAll()
    await loadStatuses()
    showToast(n > 0 ? `已为 ${n} 份资料排队生成上下文前缀（会消耗对话模型额度）` : '没有需要生成上下文前缀的资料')
  } catch (e) {
    showToast(String(e))
  } finally {
    busyAction.value = ''
  }
}

function reindexAll() {
  if (busyAction.value) return
  const extra = contextEnabled.value ? '如果开启了上下文前缀，重新入库还会消耗对话模型额度。' : ''
  askConfirm({
    title: '重新索引全部资料',
    message: '将重新解析、分块，并按当前设置重建全部知识的索引。',
    hint: `可能耗时并消耗已配置的模型额度。${extra}`,
    confirmText: '开始重新索引',
    tone: 'default',
    action: doReindexAll,
  })
}

async function doReindexAll() {
  if (busyAction.value) return
  busyAction.value = 'reindex'
  try {
    const n = await tauriApi.kbReindexAll()
    await loadStatuses()
    showToast(n > 0 ? `已把 ${n} 份资料排队重新索引` : '知识库还没有资料')
  } catch (e) {
    showToast(String(e))
  } finally {
    busyAction.value = ''
  }
}

const contextModelOptions = computed(() => {
  const opts = [{ value: '', label: '默认聊天模型（跟随当前对话模型）', group: '' }]
  for (const m of chatModels.value) {
    if (m.id.startsWith('platform:')) continue
    opts.push({ value: m.id, label: `${m.provider_name || m.name} · ${m.model || m.name}`, group: '聊天模型' })
  }
  return opts
})

// ---- 常驻提示文案（§9.2 六种状态） ----
type HintKind = 'warn-unconfigured' | 'warn-untested' | 'warn-error' | 'warn-stale' | 'warn-missing' | 'ok'
const embeddingHintKind = computed<HintKind>(() => {
  if (!embeddingView.value?.configured) return 'warn-unconfigured'
  if (!embeddingView.value?.ready) return 'warn-untested'
  if (eTestState.value === 'error') return 'warn-error'
  const vs = vectorStatus.value
  if (vs?.lastError) return 'warn-error'
  if ((vs?.staleDocs ?? 0) > 0) return 'warn-stale'
  if ((vs?.missingDocs ?? 0) > 0) return 'warn-missing'
  return 'ok'
})
const embeddingOkText = computed(
  () => '已配置 Embedding 模型：知识库使用「关键词 + 语义向量」混合检索。资料文本会发送给该服务商；更换模型后旧向量不可复用，需要重新向量化。',
)
const vectorMissing = computed(() => vectorStatus.value?.missingDocs ?? 0)
const vectorStale = computed(() => vectorStatus.value?.staleDocs ?? 0)
const vectorPending = computed(() => vectorStatus.value?.pendingDocs ?? 0)
const vectorFailed = computed(() => vectorStatus.value?.failedDocs ?? 0)
const vectorLastError = computed(() => vectorStatus.value?.lastError || eTestMsg.value || '调用失败')

const layoutMismatch = computed(() => enhancement.value?.layoutMismatchDocs ?? 0)
const contextMissing = computed(() => enhancement.value?.contextMissingDocs ?? 0)
const contextFailed = computed(() => enhancement.value?.contextFailedDocs ?? 0)
const contextPending = computed(() => enhancement.value?.contextPendingDocs ?? 0)
const contextOffMismatch = computed(() => enhancement.value?.contextOffMismatchDocs ?? 0)
const anyBusy = computed(() => busyAction.value !== '')

function formatCount(n: number): string {
  return n.toLocaleString()
}
</script>

<template>
  <section id="sv-sec-kb-retrieval" class="sv-sec" aria-label="知识库检索">
    <h3 class="sv-sec-title">知识库检索</h3>
    <div class="kbr">
    <p class="kbr-lead">
      检索增强是<strong>可选</strong>的：不配置 Embedding 也能用关键词检索；所有增强未配置或调用失败都会自动回退。
      这里的 Embedding / Rerank 复用「供应商」设置里的模型与 API Key，只在下面选择模型；它们不会出现在 AI 对话的模型下拉里。
    </p>

    <!-- ============ Embedding ============ -->
    <h4 class="kbr-title">Embedding 模型（可选）</h4>
    <div class="kbr-model-row">
      <div class="kbr-model-desc">
        <p class="kbr-desc">
          用于检索召回，不负责生成回答。模型来自供应商设置（OpenAI 兼容的 <code>/embeddings</code> 服务）；Key 复用供应商条目的钥匙串。
        </p>
        <p class="kbr-desc kbr-desc-sub">
          来自供应商设置，复用其 Base URL 与 API Key。
          当前：{{ embeddingView?.configured ? `${embeddingView.providerName || '供应商'} · ${embeddingView.model}` : '未配置' }}；向量维度：{{ eDim ?? '未测试' }}
        </p>
      </div>
      <AppSelect
        class="kbr-model-select"
        :model-value="eModelId"
        :options="embeddingModelOptions"
        :menu-min-width="320"
        :disabled="eBusy"
        aria-label="向量模型"
        @update:model-value="selectEmbeddingModel"
      />
    </div>
    <div class="kbr-actions">
      <button type="button" class="kbr-btn" :disabled="eBusy" @click="testEmbedding">测试连通</button>
      <button type="button" class="kbr-btn primary" :disabled="eBusy" @click="saveEmbedding">保存</button>
      <button type="button" class="kbr-btn ghost" :disabled="eBusy" @click="clearEmbedding">清空 / 停用</button>
      <span v-if="eTestMsg" class="kbr-test" :class="eTestState">{{ eTestMsg }}</span>
    </div>

    <!-- 常驻提示（不折叠、不隐藏；随状态变化） -->
    <div class="kbr-hint" :class="embeddingHintKind" role="status">
      <div class="kbr-hint-label">Embedding 准确率提示</div>
      <template v-if="embeddingHintKind === 'warn-unconfigured'">
        <strong>未配置 Embedding 模型：知识库将只使用关键词检索。</strong>
        换一种说法提问（同义词、口语化、跨语言）时可能找不到相关资料，<strong>回答的准确率会下降</strong>。
        配置并保存后改用「关键词 + 语义」混合检索；已入库的资料需要重新向量化。
      </template>
      <template v-else-if="embeddingHintKind === 'warn-untested'">
        <strong>已填写配置但还没有测试出向量维度：当前只按关键词检索，回答的准确率会下降。</strong>
        请点「测试连通」，成功后再保存，才能启用混合检索。
      </template>
      <template v-else-if="embeddingHintKind === 'warn-error'">
        <strong>Embedding 服务不可用（{{ vectorLastError }}）：已回退到关键词检索，回答的准确率会下降。</strong>
        <button type="button" class="kbr-inline-btn" :disabled="eBusy" @click="testEmbedding">重试</button>
        <button type="button" class="kbr-inline-btn" :disabled="busyAction !== ''" @click="revectorize">重新向量化</button>
      </template>
      <template v-else-if="embeddingHintKind === 'warn-stale'">
        <strong>Embedding 模型已更换：旧向量不再使用。还有 {{ formatCount(vectorStale) }} 份资料需要重新向量化，期间只按关键词检索。</strong>
        <button type="button" class="kbr-inline-btn" :disabled="anyBusy" @click="revectorize">开始重新向量化</button>
        <span v-if="vectorFailed > 0" class="kbr-hint-sub">另有 {{ vectorFailed }} 份向量化失败：{{ vectorLastError }}</span>
      </template>
      <template v-else-if="embeddingHintKind === 'warn-missing'">
        <strong>还有 {{ formatCount(vectorMissing) }} 份资料尚未向量化，当前它们只按关键词检索。</strong>
        <button type="button" class="kbr-inline-btn" :disabled="anyBusy" @click="revectorize">为已有资料补建向量</button>
        <span v-if="vectorPending > 0" class="kbr-hint-sub">队列中 {{ vectorPending }} 份…</span>
        <span v-if="vectorFailed > 0" class="kbr-hint-sub">有 {{ vectorFailed }} 份失败：{{ vectorLastError }}</span>
      </template>
      <template v-else>
        {{ embeddingOkText }}
      </template>
    </div>

    <!-- ============ Rerank ============ -->
    <h4 class="kbr-title">Rerank 模型（可选）</h4>
    <div class="kbr-model-row">
      <div class="kbr-model-desc">
        <p class="kbr-desc">
          先做关键词 / 向量融合召回，再让 Rerank 模型对候选重新打分（catch 候选最多 30 条 → top-k）。
          未配置时只按融合排序；失败会自动回退融合排序，不阻塞回答。
        </p>
        <p class="kbr-desc kbr-desc-sub">
          来自供应商设置，复用其 Base URL 与 API Key。
          当前：{{ rerankView?.configured ? `${rerankView.providerName || '供应商'} · ${rerankView.model}` : '未配置' }}
        </p>
      </div>
      <AppSelect
        class="kbr-model-select"
        :model-value="rModelId"
        :options="rerankModelOptions"
        :menu-min-width="320"
        :disabled="rBusy"
        aria-label="重排模型"
        @update:model-value="selectRerankModel"
      />
    </div>
    <div class="kbr-actions">
      <button type="button" class="kbr-btn" :disabled="rBusy" @click="testRerank">测试连通</button>
      <button type="button" class="kbr-btn primary" :disabled="rBusy" @click="saveRerank">保存</button>
      <button type="button" class="kbr-btn ghost" :disabled="rBusy" @click="clearRerank">清空</button>
      <span v-if="rTestMsg" class="kbr-test" :class="rTestState">{{ rTestMsg }}</span>
    </div>
    <div class="kbr-hint small" :class="rerankView?.configured ? 'ok' : 'neutral'">
      <template v-if="rerankView?.configured">
        已配置 Rerank 模型：检索时会对候选重新打分（更准，但更慢、有额外费用）；失败会自动回退融合排序。
      </template>
      <template v-else>
        未配置 Rerank 模型：只按关键词 / 向量融合排序；配置后会对候选重新打分（更准，但更慢、有额外费用）。
      </template>
    </div>

    <!-- ============ 上下文前缀 ============ -->
    <div class="kbr-switch-row">
      <div class="kbr-switch-info">
        <div class="kbr-switch-name">Contextual Retrieval 上下文前缀</div>
        <div class="kbr-switch-desc">
          开启后入库时用模型给每个片段生成 50–100 字上下文再索引，提升召回；会额外消耗对话模型额度。
          已有资料需点「生成上下文前缀」（{{ formatCount(contextMissing) }} 份）；关闭 / 改模型后要重新索引才生效。
        </div>
      </div>
      <button
        class="toggle"
        role="switch"
        type="button"
        :aria-checked="contextEnabled"
        :class="{ on: contextEnabled }"
        :disabled="anyBusy"
        @click="saveEnhancement({ contextEnabled: !contextEnabled })"
      >
        <span class="toggle-knob"></span>
      </button>
    </div>
    <div class="kbr-inline-form">
      <span class="kbr-inline-label">生成前缀用的模型</span>
      <AppSelect
        class="kbr-model-select"
        :model-value="contextModel"
        :options="contextModelOptions"
        :menu-min-width="300"
        :disabled="!contextEnabled || anyBusy"
        aria-label="上下文前缀生成模型"
        @update:model-value="(v: string) => saveEnhancement({ contextModel: v })"
      />
      <span class="kbr-inline-tip">默认跟随当前对话选中的模型（上次对话用的模型）；也可选一个更便宜的聊天模型。</span>
    </div>
    <div v-if="contextEnabled" class="kbr-hint small" :class="contextMissing > 0 ? 'warn-missing' : 'ok'">
      <template v-if="contextMissing > 0">
        已有 {{ formatCount(contextMissing) }} 份资料未生成上下文前缀（或前缀来自旧模型）。
        <button type="button" class="kbr-inline-btn" :disabled="anyBusy" @click="generateContexts">
          {{ contextFailed > 0 || contextPending > 0 ? '继续 / 重试生成' : '开始生成' }}
        </button>
        <span v-if="contextPending > 0" class="kbr-hint-sub">队列中 {{ contextPending }} 份…</span>
        <span v-if="contextFailed > 0" class="kbr-hint-sub">
          有 {{ contextFailed }} 份生成失败{{ enhancement?.contextError ? `：${enhancement.contextError}` : '' }}，可重试；失败不影响关键词检索。
        </span>
      </template>
      <template v-else>
        上下文前缀已就绪（{{ formatCount(enhancement?.contextReadyDocs ?? 0) }} 份）；检索用「前缀 + 原文」，引用只展示原文。
      </template>
    </div>
    <div v-else-if="contextOffMismatch > 0" class="kbr-hint small warn-missing">
      已关闭上下文前缀，但有 {{ formatCount(contextOffMismatch) }} 份资料仍带着旧前缀索引；重新索引后才会完全生效。
      <button type="button" class="kbr-inline-btn" :disabled="anyBusy" @click="reindexAll">重新索引全部资料</button>
    </div>

    <!-- ============ 父子分块 ============ -->
    <div class="kbr-switch-row">
      <div class="kbr-switch-info">
        <div class="kbr-switch-name">父子分块</div>
        <div class="kbr-switch-desc">
          小块检索（300–450 字），命中后返回父段完整上下文（1,200–2,000 字）；改动后需重新索引已有资料。不消耗模型额度。
        </div>
      </div>
      <button
        class="toggle"
        role="switch"
        type="button"
        :aria-checked="parentChildEnabled"
        :class="{ on: parentChildEnabled }"
        :disabled="anyBusy"
        @click="saveEnhancement({ parentChildEnabled: !parentChildEnabled })"
      >
        <span class="toggle-knob"></span>
      </button>
    </div>
    <div v-if="layoutMismatch > 0" class="kbr-hint small warn-missing">
      切块方式已改变：有 {{ formatCount(layoutMismatch) }} 份资料需要重新索引后才按当前设置生效（旧索引仍可正常检索）。
      <button type="button" class="kbr-inline-btn" :disabled="anyBusy" @click="reindexAll">重新索引全部资料</button>
    </div>
    <div v-else class="kbr-hint small neutral">
      当前索引的切块方式与设置一致。<button type="button" class="kbr-inline-btn" :disabled="anyBusy" @click="reindexAll">重新索引全部资料</button>
    </div>

    <p class="kbr-foot">
      以上增强全部可选、默认关闭或未配置；检索测试入口在知识库页头（不调用生成模型、不花 AI 额度）。
    </p>

    <ConfirmDialog
      :visible="confirmState !== null"
      :title="confirmState?.title ?? ''"
      :message="confirmState?.message ?? ''"
      :hint="confirmState?.hint ?? ''"
      :confirm-text="confirmState?.confirmText ?? '确认'"
      :tone="confirmState?.tone ?? 'default'"
      @confirm="onConfirmYes"
      @cancel="confirmState = null"
    />
    </div>
  </section>
</template>

<style scoped>
.kbr { display: flex; flex-direction: column; gap: 10px; min-width: 0; }
.kbr-lead { margin: 0 0 2px; font-size: 12px; line-height: 1.65; color: var(--text-3); }
.kbr-title { margin: 12px 0 0; font-size: 13px; font-weight: 650; color: var(--text-1); }
.kbr-desc { margin: 0; font-size: 12px; line-height: 1.6; color: var(--text-3); }
.kbr-desc code { font-family: ui-monospace, SFMono-Regular, Consolas, monospace; font-size: 11px; color: var(--text-2); }
.kbr-form { display: grid; grid-template-columns: repeat(2, minmax(0, 1fr)); gap: 8px 12px; }
.kbr-field { display: flex; flex-direction: column; gap: 4px; font-size: 11.5px; color: var(--text-3); min-width: 0; }
.kbr-field .field-input { width: 100%; }
.kbr-field-dim { justify-content: flex-start; }
.kbr-dim { height: 32px; display: inline-flex; align-items: center; font-size: 12.5px; color: var(--text-2); font-variant-numeric: tabular-nums; }
.kbr-actions { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; }
.kbr-btn { display: inline-flex; align-items: center; gap: 5px; height: 30px; padding: 0 12px; border: 1px solid var(--border-soft); border-radius: 8px; background: var(--bg-card-soft); color: var(--text-1); font-size: 12px; cursor: pointer; }
.kbr-btn:hover:not(:disabled) { border-color: var(--brand-500); color: var(--brand-500); }
.kbr-btn:active:not(:disabled) { transform: scale(0.97); }
.kbr-btn.primary { background: var(--brand-500); border-color: var(--brand-500); color: var(--text-on-accent); }
.kbr-btn.primary:hover:not(:disabled) { background: var(--brand-600); border-color: var(--brand-600); color: var(--text-on-accent); }
.kbr-btn.ghost { background: transparent; }
.kbr-btn:disabled { opacity: 0.55; cursor: default; }
.kbr-test { font-size: 12px; color: var(--text-3); }
.kbr-test.ok { color: var(--c-green-ink); }
.kbr-test.error { color: var(--c-red-ink); }
.kbr-hint { border: 1px dashed var(--border-strong); border-radius: 10px; padding: 9px 11px; font-size: 12px; line-height: 1.65; color: var(--text-2); background: color-mix(in srgb, var(--bg-card-soft) 62%, transparent); }
.kbr-hint.small { font-size: 11.5px; padding: 7px 10px; }
.kbr-hint.warn-unconfigured, .kbr-hint.warn-untested, .kbr-hint.warn-stale, .kbr-hint.warn-missing { border-color: color-mix(in srgb, var(--c-orange-ink) 42%, var(--border-soft)); background: color-mix(in srgb, var(--c-yellow-soft) 24%, transparent); color: var(--text-1); }
.kbr-hint.warn-error { border-color: color-mix(in srgb, var(--c-red-ink) 42%, var(--border-soft)); background: color-mix(in srgb, var(--c-red-soft) 24%, transparent); color: var(--text-1); }
.kbr-hint.ok { border-style: solid; border-color: color-mix(in srgb, var(--c-green-ink) 28%, var(--border-soft)); }
.kbr-hint.neutral { border-style: solid; }
.kbr-hint strong { font-weight: 650; }
.kbr-hint-label { font-size: 10.5px; font-weight: 600; letter-spacing: .02em; color: var(--text-3); margin-bottom: 2px; }
.kbr-inline-btn { margin-left: 8px; border: none; background: transparent; color: var(--brand-500); font-size: 12px; font-weight: 600; cursor: pointer; padding: 0; }
.kbr-inline-btn:hover:not(:disabled) { text-decoration: underline; }
.kbr-inline-btn:disabled { opacity: 0.5; cursor: default; }
.kbr-hint-sub { display: block; margin-top: 3px; font-size: 11.5px; color: var(--text-3); }
.kbr-switch-row { display: flex; align-items: flex-start; justify-content: space-between; gap: 18px; margin-top: 14px; }
.kbr-switch-info { min-width: 0; }
.kbr-switch-name { font-size: 13px; font-weight: 600; color: var(--text-1); }
.kbr-switch-desc { margin-top: 3px; font-size: 12px; line-height: 1.65; color: var(--text-3); }
.kbr-inline-form { display: flex; align-items: center; gap: 8px; flex-wrap: wrap; margin-top: 8px; }
.kbr-inline-label { font-size: 12px; color: var(--text-2); }
.kbr-model-select { width: 240px; flex: none; }
/* AppSelect 根是 fragment（按钮经 $attrs 拿 class，但父级 scoped 的 data-v 落不到按钮上）→ 用 :deep 才能生效 */
.kbr-inline-form :deep(.kbr-model-select) { width: 240px; flex: none; }
.kbr-inline-tip { font-size: 11.5px; color: var(--text-3); }
.kbr-inline-form-right :deep(.kbr-model-select) { margin-left: auto; }
.kbr-inline-form-right .kbr-inline-tip { flex-basis: 100%; }
/* 向量 / 重排模型行：左侧说明（两段文字），右侧模型选择下拉，与说明同一行 */
.kbr-model-row { display: flex; align-items: flex-start; gap: 12px; margin: 4px 0 8px; }
.kbr-model-desc { flex: 1; min-width: 0; display: flex; flex-direction: column; gap: 4px; }
.kbr-model-desc .kbr-desc { margin: 0; }
.kbr-desc-sub { font-size: 11.5px; color: var(--text-3); }
.kbr-model-row :deep(.kbr-model-select) { width: 240px; flex: none; }
.kbr-foot { margin: 10px 0 0; font-size: 11.5px; color: var(--text-3); line-height: 1.6; }
@media (max-width: 760px) {
  .kbr-form { grid-template-columns: 1fr; }
  .kbr-switch-row { gap: 10px; }
  .kbr-model-select { width: 100%; }
}
</style>
