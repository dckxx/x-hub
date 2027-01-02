/**
 * 扩展主题令牌：把宿主的主题（CSS 变量解析后的实际值）收集并广播给扩展 iframe。
 *
 * 扩展入口 HTML 由 `read_extension_entry` 注入桥脚本，桥脚本在 iframe 内
 * 把令牌写成 `--xhub-*` CSS 变量 + `data-xhub-theme`，扩展 CSS 直接
 * `var(--xhub-accent)` 等即可跟随宿主换色/换主题，无需写任何 JS。
 */

/** 扩展 iframe 内暴露的令牌形态 */
export interface XHubThemeTokens {
  mode: 'light' | 'dark'
  preset: string | null
  accent: string
  /** 壁纸状态：扩展据此启停文字光晕等透底可读性样式（桥脚本转写为 data-xhub-wallpaper* 属性） */
  wallpaper: { on: boolean; clear: boolean; immersive: boolean }
  tokens: Record<string, string>
}

/** 宿主根元素变量名 → 扩展令牌字段名（对齐桥脚本 applyTheme 的 map） */
const TOKEN_MAP: Record<string, string> = {
  accent: '--accent',
  brand: '--brand-500',
  brandSoft: '--brand-50',
  bgCard: '--bg-card-solid',
  surface: '--frost-surface',
  text1: '--text-1',
  text2: '--text-2',
  text3: '--text-3',
  border: '--border-soft',
  red: '--c-red',
  green: '--c-green',
  yellow: '--c-yellow',
  blue: '--c-blue',
  orange: '--c-orange',
  radiusLg: '--radius-lg',
}

/** 读取宿主主题令牌（颜色值已由 getComputedStyle 计算） */
export function collectThemeTokens(): XHubThemeTokens {
  const root = document.documentElement
  // 壁纸态可读性覆盖（压墨/白墨的 --text-*）作用在 .sidebar/.title-bar/main 作用域而非根元素，
  // 必须从 main 读取，扩展拿到的文字令牌才会跟随壁纸模式翻转
  const scope = document.querySelector('main') ?? root
  const cs = getComputedStyle(scope)
  const tokens: Record<string, string> = {}
  for (const [key, varName] of Object.entries(TOKEN_MAP)) {
    tokens[key] = cs.getPropertyValue(varName).trim()
  }
  // 页面背景是渐变（预设 --app-bg 覆盖，否则 --bg-page-surface），不是纯色 --bg-page
  const appBg = cs.getPropertyValue('--app-bg').trim()
  tokens.bgPage = appBg || cs.getPropertyValue('--bg-page-surface').trim()

  const wallpaper = {
    on: root.dataset.wallpaper === '1',
    clear: root.dataset.wallpaperClear === '1',
    immersive: root.dataset.immersive === '1',
  }

  // 扩展该铺的「页面底」（--xhub-page-bg）：
  //  - 无壁纸 → 宿主整页背景，与其它 View 的观感严格一致；
  //  - **有壁纸 → 必须 transparent**：--app-bg 是 alpha=1 的不透明渐变，扩展拿它铺底会把壁纸
  //    整块盖住——而 view/window 形态的容器链（.view-extension → .extension-view → iframe）本来就是
  //    全透明的，等扩展自己画背景；透底态宿主又把 --text-* 翻白，不透明浅底直接变成「白底白字」。
  //    扩展一律 `background: var(--xhub-page-bg, transparent)` 即可两种形态都对。
  tokens.pageBg = wallpaper.on ? 'transparent' : tokens.bgPage

  const mode = root.dataset.theme === 'dark' ? 'dark' : 'light'
  const preset = root.dataset.preset ?? null
  const accent = cs.getPropertyValue('--accent').trim()
  return { mode, preset, accent, wallpaper, tokens }
}

/** 活动扩展 iframe 注册表：frame → 扩展 id / origin / 形态（主题广播 + 事件路由 + 快捷键投递共用）。
 *  origin 在入口 URL 解析后才非空，因此「origin 非空」即「帧已真正加载过入口」 */
const activeFrames = new Map<HTMLIFrameElement, { extId: string; origin: string; surface: string }>()

export function registerExtensionFrame(
  el: HTMLIFrameElement | null,
  extId: string,
  origin = '',
  surface = '',
) {
  if (el) {
    // 重注册时保留已解析的 origin（切扩展 / 切形态会先 unregister 再 register，origin 此刻可能还没算出来）
    const prev = activeFrames.get(el)
    activeFrames.set(el, { extId, origin: origin || prev?.origin || '', surface })
  }
}

export function unregisterExtensionFrame(el: HTMLIFrameElement | null) {
  if (!el) return
  activeFrames.delete(el)
  for (const [id, call] of pendingCalls) {
    if (call.fromFrame === el || call.targetFrame === el) {
      clearTimeout(call.timer)
      pendingCalls.delete(id)
    }
  }
}

/** 把当前主题广播给所有活动扩展 iframe（iframe 内桥脚本负责应用） */
export function broadcastThemeToFrames() {
  const theme = collectThemeTokens()
  for (const [frame, { origin }] of activeFrames) {
    if (origin) frame.contentWindow?.postMessage({ __xhub: true, type: 'theme', theme }, origin)
  }
}

/**
 * 把一条扩展自定义事件广播给所有其它扩展 iframe（跳过来源自己）。
 * 权限校验（events.emit 需 manifest 声明 `events` 权限）已在调用方经 Rust 完成。
 */
export function broadcastExtensionEvent(fromExtId: string, event: string, payload: unknown) {
  for (const [frame, { extId, origin }] of activeFrames) {
    if (extId === fromExtId || !origin) continue
    frame.contentWindow?.postMessage(
      { __xhub: true, type: 'event', event, payload, from: fromExtId },
      origin,
    )
  }
}

/**
 * 把一条宿主事件定向投递给某扩展的全部 iframe（view/module 等多形态并存时都收到）。
 * 典型用途：标题栏小部件按钮点击 → `titlebar.action` 回传给占用它的扩展。
 * 与广播 broadcastExtensionEvent 的区别：只发给目标扩展、跳过白名单校验——
 * 调用侧（宿主 UI）自己把关。
 */
export function sendEventToExtension(extId: string, event: string, payload: unknown, surface?: string) {
  for (const [frame, meta] of activeFrames) {
    if (meta.extId !== extId || !meta.origin) continue
    // 指定 surface 时只投给对应形态的 iframe（多形态并存不串）；background 只投一处
    if (surface !== undefined && surface !== 'background' && meta.surface !== surface) continue
    frame.contentWindow?.postMessage({ __xhub: true, type: 'event', event, payload }, meta.origin)
    if (surface === 'background') break
  }
}

/** 某个 iframe 注册时的 surface（flush 待投递队列时按 extId+surface 精确取） */
export function extensionFrameSurface(frame: HTMLIFrameElement): string | undefined {
  return activeFrames.get(frame)?.surface
}

/**
 * 某扩展某形态的 iframe 是否已真正加载（入口已解析、桥脚本能收消息）。
 * 快捷键触发时据此决定「只切视图 + 投递」还是「走完整打开流程 + 入队补投」——
 * 已打开的扩展不能因快捷键重载（会丢扩展内未保存的状态）。
 */
export function hasLiveExtensionFrame(extId: string, surface?: string): boolean {
  for (const meta of activeFrames.values()) {
    if (meta.extId !== extId || !meta.origin) continue
    if (surface === undefined || meta.surface === surface) return true
  }
  return false
}

/**
 * 宿主 → 扩展的待投递队列：iframe 还没加载完时 postMessage 没有监听者会被直接丢弃，
 * 先记下来，等该扩展任一 iframe 发出首条桥消息（证明桥脚本已在跑）再由
 * useExtensionFrame 取走投递。与「首帧补发 variant」同一模式。
 */
const pendingEvents = new Map<string, Array<{ event: string; payload: unknown }>>()
/** 每个 (extId, surface) 最多保留的待投递事件数：避免 iframe 一直没加载时无限堆积 */
const PENDING_EVENTS_MAX = 32
const queueKey = (extId: string, surface?: string) => `${extId}\u0000${surface ?? ''}`

export function queueExtensionEvent(extId: string, event: string, payload: unknown, surface?: string) {
  const key = queueKey(extId, surface)
  const list = pendingEvents.get(key) ?? []
  list.push({ event, payload })
  if (list.length > PENDING_EVENTS_MAX) list.splice(0, list.length - PENDING_EVENTS_MAX)
  pendingEvents.set(key, list)
}

/** 取走（并清空）某扩展某形态的待投递事件（surface 缺省 = 未指定形态的那一桶） */
export function takeQueuedExtensionEvents(extId: string, surface?: string): Array<{ event: string; payload: unknown }> {
  const key = queueKey(extId, surface)
  const list = pendingEvents.get(key)
  pendingEvents.delete(key)
  return list ?? []
}

// ---------------------------------------------------------------------------
// 跨扩展调用 RPC：调用方 iframe → 主窗口 → 目标 iframe → 主窗口 → 调用方
// ---------------------------------------------------------------------------

/** 待回传的跨扩展调用：requestId → 调用方 frame（模块级，跨 useExtensionFrame 实例共享） */
let nextCallId = 0
const pendingCalls = new Map<number, {
  fromFrame: HTMLIFrameElement; targetFrame: HTMLIFrameElement; requestId: number
  origin: string; timer: ReturnType<typeof setTimeout>
}>()

/** 把一次跨扩展调用路由到目标扩展 iframe；目标未打开则直接回错误 */
export function routeExtensionCall(
  fromFrame: HTMLIFrameElement,
  requestId: number,
  targetId: string,
  method: string,
  payload: unknown,
) {
  const fromOrigin = activeFrames.get(fromFrame)?.origin
  if (!fromOrigin) return
  for (const [frame, { extId, origin }] of activeFrames) {
    if (extId === targetId && origin) {
      const id = ++nextCallId
      const timer = setTimeout(() => {
        pendingCalls.delete(id)
        fromFrame.contentWindow?.postMessage({ __xhub: true, type: 'xhub-call-result', id: requestId,
          ok: false, error: { message: '扩展调用超时' } }, fromOrigin)
      }, 30_000)
      pendingCalls.set(id, { fromFrame, targetFrame: frame, requestId, origin: fromOrigin, timer })
      frame.contentWindow?.postMessage(
        { __xhub: true, type: 'xhub-call-req', id, method, payload },
        origin,
      )
      return
    }
  }
  fromFrame.contentWindow?.postMessage(
    {
      __xhub: true,
      type: 'xhub-call-result',
      id: requestId,
      ok: false,
      error: { message: `目标扩展「${targetId}」未打开，请先在扩展中心打开它再调用` },
    },
    fromOrigin,
  )
}

/** 把目标扩展的调用结果回传给发起调用的 iframe */
export function routeExtensionCallResult(
  targetFrame: HTMLIFrameElement,
  requestId: number,
  ok: boolean,
  data: unknown,
  error: unknown,
) {
  const call = pendingCalls.get(requestId)
  if (!call || call.targetFrame !== targetFrame) return
  pendingCalls.delete(requestId)
  clearTimeout(call.timer)
  call.fromFrame.contentWindow?.postMessage(
    { __xhub: true, type: 'xhub-call-result', id: call.requestId, ok, data, error },
    call.origin,
  )
}
