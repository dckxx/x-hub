# 桥 API（window.xhub）

> **何时读我**：要用宿主数据、存储、配置、事件、文件导出、service 请求时。**先在这里确认 API 是否已实现、需要什么权限**，再写代码。

宿主在加载扩展入口 HTML 时**自动注入** `window.xhub`。扩展脚本直接调用，**不要 `import` 任何 xhub 包**。

所有方法返回 `Promise`，失败 reject 带 `code` 的 `Error`（`PERMISSION_DENIED`、`NOT_FOUND`、`VERSION_CONFLICT` 等）。

## 权限速查

| 命名空间 | 权限 |
|---|---|
| `runtime.*`（`openExternal` 除外）、`storage.*`、`config.*`、`theme.*`、`service.request`、`xhub.openPermissions` | **无需权限** |
| `xhub.openExternal`（打开外链，默认应用内浏览器） | `open-url` |
| 扩展页 `<iframe src="http/https">` 嵌外部网页（不是桥 API） | `embed-web` |
| `data.*` 读方法 | `data:read` |
| `data.*` 写方法 | `data:write` |
| `sharedStorage.*` | `shared-storage` |
| `fs.saveText` / `saveFile` / `saveAs` | `fs` |
| `events.emit` | `events` |
| `ui.notify`（推送右下角通知） | `notify` |
| `titlebar.set` / `titlebar.clear`（主窗标题栏小部件） | `titlebar` |
| `clipboard.readText` / `clipboard.writeText`（系统剪贴板） | `clipboard` |
| `shortcut.set` / `shortcut.reset`（改 / 恢复扩展快捷键） | `shortcut` |
| `shortcut.record`、`shortcut.list` | 无需权限 |
| `events.on`、`xhub.expose` | 无需权限 |
| `net.fetch`（**@planned 未实现**） | `network` |

> **`network` 当前不对应任何可用 API**：它唯一生效的地方是 service 后端对外监听（`manifest.backend.host` 非回环）。普通扩展、包括后端自己发外部请求的 service 扩展，都**不需要**它。详见 `manifest.md` 的 `backend` 表。

**权限是怎么被检查的**：宿主与发布预检会**静态扫描**扩展目录里的 `.html/.js/.mjs/.cjs`，把出现的 `xhub.…` 调用链反推成所需权限，再和 `manifest.permissions` 对账——**代码用到却没声明 = 发布被 error 挡住**；声明了代码里没有 = warn（`network` 除外，它无法静态检测）。扫描是纯文本匹配，注释里写的调用示例也算数。完整规则见 `debug-deploy.md` 的「平台关卡会查什么」。

## 已实现（done，可直接用）

```js
await window.xhub.runtime.info()   // { id, name, version, runtime, serviceReady, proxyPrefix, capabilities }
window.xhub.runtime.open(surface)  // 打开指定形态（view/window/drawer/module），无需权限
await window.xhub.runtime.callExtension('com.x-hub.token-stats', 'getData', {})  // 调其它扩展暴露的方法

// 打开外链（需 manifest 声明 "open-url" 权限；只放行 http/https）。
// 默认在**应用内置浏览器窗口**打开；用户可在扩展详情弹窗把单个扩展改为「浏览器」（系统默认浏览器）
window.xhub.openExternal('https://example.com')
// 普通写法 <a href="https://…"> 也可以：桥会拦截外链点击统一走 openExternal（遵循同一设置），
// 但因此**别在 http(s) 外链的 <a> 上绑自己的 click 逻辑**（会被宿主吞掉）；需要自定义行为就用按钮。
// ⚠️ 扩展里**不要**用 target="_blank" 或 window.open 开外链：宿主用 Tauri/wry 承载 iframe，
// wry 在宿主未注册新窗口处理器时对 WebView2 的 NewWindowRequested 直接 SetHandled(true) 拒绝，
// 两种写法在宿主里都是**静默失效**（点了没反应，只有浏览器直开预览时才"看起来正常"）。

// 请求宿主打开本扩展的设置/授权弹窗（无需权限）。典型用途：service 后端未授权时，
// 页面给「去授权」按钮，点了直接落到该扩展的权限管理，省得用户自己找入口
window.xhub.openPermissions()

await window.xhub.storage.get(key)        // 无则 null；按扩展隔离持久化
await window.xhub.storage.set(key, value) // value 需可 JSON 序列化
await window.xhub.storage.remove(key)
await window.xhub.storage.clear()

// 扩展共享存储（需 shared-storage 权限）。key 由宿主自动加 `ext:<本扩展 id>:`
// 命名空间，代码里只写业务 key——不要自己拼前缀。
await window.xhub.sharedStorage.get(key)     // 本扩展命名空间；无则 null
await window.xhub.sharedStorage.set(key, value)
await window.xhub.sharedStorage.remove(key)  // 同时清掉同名的旧版平铺 key
// 显式跨扩展读取（B 方案）：读 ownerId 命名空间里的值，无则 null。
// ⚠️ 老宿主没有 getFrom，调用前先特性探测，不可用时降级
await window.xhub.sharedStorage.getFrom('com.example.producer', key)

await window.xhub.config.all()            // 合并后的完整配置对象
await window.xhub.config.get(key)         // 用户覆盖值 ?? manifest.config 默认 ?? null
await window.xhub.config.set(key, value)  // 写用户覆盖层（升级扩展不冲掉）
await window.xhub.config.remove(key)      // 删用户覆盖，回退默认

await window.xhub.theme.get()             // { mode, preset, accent, wallpaper, tokens }
window.xhub.events.on('theme-changed', fn)  // 返回取消订阅函数
window.xhub.events.on('xhub:variant-changed', fn)  // module 形态切换
window.xhub.events.on('titlebar.action', fn)  // 标题栏小部件按钮点击（宿主定向回传，见 titlebar.* 节）
window.xhub.events.on('shortcut', fn)         // 全局快捷键按下（宿主定向回传 { action, surface }，见 shortcut.* 节）
window.xhub.events.on('my-event', fn)       // 订阅其它扩展广播的自定义事件
window.xhub.events.emit('my-event', data)   // 广播给其它扩展（需 permissions: ["events"]）
window.xhub.expose('getData', fn)           // 暴露方法给其它扩展（配合 manifest.expose）

// 推送一条右下角通知（需 permissions: ["notify"]）；复用宿主自绘通知窗，
// title 截 80、body 截 300 字符，正文卡片最多 3 行。适合「后台任务完成」这类非阻塞提示。
await window.xhub.ui.notify('同步完成', '已更新 12 条记录')

// 剪贴板（需 permissions: ["clipboard"]）。writeText 写入纯文本并进宿主剪贴板历史
// （用户 Ctrl+` 能看到，≤10MB）；readText 读当前剪贴板文本，剪贴板是图片/文件时返回空串。
// ⚠️ readText 能读到用户复制的一切文本（含密码），宿主会在权限弹窗里向用户交代清楚，
// 扩展应在界面文案里同样说明用途，不要静默轮询剪贴板。
await window.xhub.clipboard.writeText('要复制的内容')
const text = await window.xhub.clipboard.readText()

// 标题栏小部件（需 permissions: ["titlebar"]；**仅常驻运行时展示**，详见下节）
await window.xhub.titlebar.set({ kind: 'status', title: '同步中', progress: 0.6 })
window.xhub.titlebar.clear()

// 快捷键（record/list 无需权限；set/reset 需 permissions: ["shortcut"]，详见下节）
const stop = window.xhub.shortcut.record((key) => { /* 归一化键串，Esc 取消回调 null */ })
await window.xhub.shortcut.list()                      // 本扩展全部 action 的键与状态
await window.xhub.shortcut.set('translate', 'Alt+Y')   // 改键（只能在 manifest 已声明的 action 内）
await window.xhub.shortcut.reset('translate')          // 恢复 manifest 默认键

await window.xhub.service.request('/api/x', { method, headers, body })  // 仅 service 扩展
// → XHubHttpResult { status, headers, text(), json() }

// ---- 把文件存到「系统下载」目录（需 fs 权限；单文件 ≤64MB，重名自动去重）----
await window.xhub.fs.saveText({ name, content })   // 文本 → { path, name }
await window.xhub.fs.saveFile({ name, base64 })    // 二进制 → { path, name }
await window.xhub.fs.saveAs({ name, base64 })      // 弹系统「保存到…」对话框；取消返回 { canceled: true }
```

### 共享存储 `sharedStorage.*`（命名空间 + 显式跨扩展读取）

物理上是一个全局文件 `<数据根>/extensions/.shared-storage.json`，但**宿主会按扩展自动隔离**，作者按下面的规则用即可：

| 操作 | 落地 key | 说明 |
|---|---|---|
| `get/set/remove(key)` | `ext:<本扩展 id>:<key>` | 只碰自己的命名空间。同名业务 key 在 A、B 两个扩展之间互不影响 |
| `getFrom(ownerId, key)` | `ext:<ownerId>:<key>` | 显式读别家数据；`ownerId` 只能是反向域名（字母数字与 `._-`），含 `:` 直接 `INVALID_ARGUMENT` |

约定与兼容性：

- **业务 key 写裸名**（`apiKey` / `lastData`），别自己拼 `ext:...` 前缀——宿主会再包一层；也**不要用 `ext:` 开头命名业务 key**（该前缀保留给命名空间，旧键迁移兜底不会认它）。跨扩展共享一律用 `getFrom`，不要靠"猜别人的 key"。
- **共享是 opt-in 的语义**：对方扩展必须把数据写在它自己的 `get/set` 命名空间里，`getFrom` 才有东西可读；读不到返回 `null`，不是报错。
- **卸载清理**：卸载扩展时宿主删除 `ext:<该扩展 id>:` 前缀下的全部键，`storage` / `config` / `.permissions` 随扩展目录一起删除。
- **旧数据迁移（老版本升级到本版本）**：升级前写入的平铺 key 没有扩展归属。首次 `get(key)` 时若自己的命名空间为空，会回退读同名平铺 key 并复制一份到命名空间（"认领"），旧键保留——降级回老宿主/旧扩展版本仍能读到迁移前的值。`remove(key)` 会连同名平铺键一起删（否则删完重读会「复活」已删除的凭据）。
- **降级边界**：本版本写入的数据都在 `ext:<id>:` 命名空间里，老版本 x-hub 不会解析前缀，读不到（无报错）。过渡期旧平铺键仍在，迁移前的值可读。
- **老宿主没有 `getFrom`**：调用前特性探测 `typeof window.xhub.sharedStorage.getFrom === 'function'`；不可用时降级为不共享，或改走 `runtime.callExtension`。
- 有 `shared-storage` 权限的扩展**仍然可以读取任意命名空间**（`getFrom` 不额外加权限）——它是显式共享通道，不是 ACL；不要在里面放不该被别的扩展看到的数据。

### 标题栏小部件 `titlebar.*`（v0.9.4+，需 `titlebar` 权限 + 常驻）

把一条小部件推上**主窗标题栏**：`media`（媒体控制档：封面/标题/进度 + 上一曲·播放暂停·下一曲三键）或 `status`（通用信息档：文本/图标/进度/按钮自由拼装）。

- **仅常驻运行时展示**：宿主以「常驻实例在跑」为准（view 扩展被用户开了「常驻后台」或「随应用启动」，见 `surfaces.md`）。普通实例切页即销毁、没法持续更新小部件，所以**非常驻实例的调用不报错但被静默忽略**——设计上就应在常驻实例里推。
- **每个扩展一条**：再次 `set` 就是更新自己的那条，`clear()` 撤下自己的。宿主最多同显 3 条（左/中/右各一），**同一位置后推者顶掉先推者**。落位 = 用户显式设置（设置 → 外观「标题栏小部件」）> manifest 声明的作者默认（`"titlebarOptions": { "position": "left" | "center" | "right" }`，见 manifest.md）> 居中。
- **按钮点击回传**：宿主发**定向事件** `titlebar.action`（payload `{ id }`，只发给占用扩展、不是广播），用 `xhub.events.on('titlebar.action', fn)` 接。media 档固定三键的约定 id：`previous` / `play`|`pause`（按当前 playing 态二选一）/ `next`。

```js
// media 档（音乐播放器）：
await window.xhub.titlebar.set({
  kind: 'media',
  title: '歌名',             // 必填非空，截 64 字符
  subtitle: '歌手',          // 可选，截 64
  icon: '🎵',                // 可选字符图标（emoji/字形），截 8 字符
  cover: 'https://…/a.jpg',  // 可选封面：http(s) URL（≤2048 字符）或 ≤64KB 的 dataURL
  playing: true,
  positionMs: 61000,         // 播放进度毫秒；超过 durationMs 会被钳到 durationMs
  durationMs: 240000,
})
// 按钮点击：events.on('titlebar.action', ({ id }) => { /* previous / play|pause / next */ })

// status 档·段式排布（推荐）：按数组顺序拼条，宿主不理解业务语义——
// 没有进度的扩展不传 progress 段即可，也没有任何「场景专用」字段
await window.xhub.titlebar.set({
  kind: 'status',            // 缺省即 'status'
  title: '下载任务',
  segments: [
    { type: 'text', text: '↓ 2.4 MB/s' },       // tone: 'primary'（默认，粗亮）| 'muted'（细淡）
    { type: 'progress', value: 0.42 },          // 进度线 0..=1
    { type: 'bars', values: [0.2, 0.8, 0.5] },  // 高度条组，每根 0..=1，最多 32 根
    { type: 'icon', glyph: '⬇' },               // 字符图标，截 8 字符
    { type: 'actions', items: [{ id: 'open', label: '打开' }] },  // ≤3 个；点击经 titlebar.action 回传 id
    // { type: 'stack', children: [/* 段 */] },  // 嵌套容器：children ≤4、最多嵌 2 层
    // 每段都可带 width（px，钳 16..=240）或 grow: true（吃掉剩余宽度，一行通常只给一个段）
  ],
})

// status 档·扁平兼容写法：不传 segments 时按 title/subtitle/icon/progress/actions 渲染（老写法仍可用）
await window.xhub.titlebar.set({ title: '同步中', progress: 0.6, actions: [{ id: 'pause', label: '暂停' }] })
```

上限速记：文本 64 字 / 图标字形 8 字 / `segments` ≤8 / 按钮组 ≤3（`id` 截 24 字、`label` 截 8 字、缺 label 用 id）/ `cover` ≤64KB（dataURL）。结构错误（未知段类型、空必填字段、非数组）报 `INVALID_ARGUMENT`；纯超长的文本类字段自动截断不报错。

### 快捷键 `shortcut.*`（需 manifest 声明 `shortcut` 权限 + action 带 `shortcut` 字段）

扩展的**全局快捷键**由宿主持有：用户在任何应用里按键 → 宿主打开该 action 的形态 → 把 `shortcut` 事件投给扩展页面。扩展这边只做两件事：**接事件**、**（可选）让用户改键**。键的声明、上限、冲突规矩见 `manifest.md`「快捷键」节。

| 方法 | 权限 | 说明 |
|---|---|---|
| `record(cb)` | 无需 | 录制助手：**纯页面内**监听 `keydown`、不碰宿主。回调收到归一化键串（`"Ctrl+Shift+K"`，mac 上 Meta → `CommandOrControl`，显示为 ⌘），Esc 取消并回调 `null`；返回停止函数 |
| `list()` | 无需 | → `ExtensionShortcutInfo[]`，本扩展全部带 `shortcut` 字段的 action 的当前状态 |
| `set(actionId, key)` | `shortcut` | 改键，→ `ExtensionShortcutInfo`。**只能在 manifest 已声明 `shortcut` 字段的 action 内改**，不能凭空加热键 |
| `reset(actionId)` | `shortcut` | 恢复 manifest 默认键（只删 `key` 覆盖，保留该动作的启用/禁用状态），→ `ExtensionShortcutInfo` |

`ExtensionShortcutInfo`（snake_case）：

| 字段 | 说明 |
|---|---|
| `action_id` / `title` / `surface` | manifest 里那条 action 的原样 |
| `shortcut` | 作者声明的原文（空槽位为 `""`） |
| `effective_key` | **当前生效的键**：用户/扩展改过 = 改过的键，否则 = `shortcut`；`unbound` 时为 `""` |
| `customized` | 是否被改过（true 时设置页会显示「恢复默认」） |
| `state` | `active`（已注册生效）/ `unbound`（空槽位、还没设键）/ `conflict`（撞宿主键或扫描顺序靠前的扩展，让位未注册）/ `invalid`（键值非法 / 缺权限 / 超上限 / 被别的程序占用）/ `disabled`（用户关了这个动作，或用户关闭了该扩展的 `shortcut` 权限） |
| `reason` | `conflict` / `invalid` 时的原因（如「与「截图」快捷键冲突」），设置页红字就是它；`disabled` 在快捷键权限被关闭时也有原因；其余为 `null` |

**`set` / `reset` 的错误 `code`**：

- `INVALID_ARGUMENT`：actionId 不在 manifest 内、该 action 没声明 `shortcut` 字段（不能给不绑键的动作加热键）、键值非法（裸字母 / 空格）。
- `CONFLICT`：与宿主六个快捷键或**其它扩展正在生效**的键物理同键——`message` 点名是谁（「与「截图」快捷键冲突，请换一个组合」）。**冲突时不会保存**，用户当前的键保持原样。
- `PERMISSION_DENIED`：没声明 `shortcut` 权限，或用户在设置里关掉了它。

把 `message` 原样展示给用户即可，与宿主设置页同一文案。

**触发事件**：`xhub.events.on('shortcut', ({ action, surface }) => { … })`——`action` 是 actionId。宿主**先打开该 action 的 surface、再投事件**：目标页面已打开则直接切过去、**不重载**（扩展里的未保存输入不会丢）；页面还没加载完时按下的事件，会在页面发出首条桥消息后补投，不会丢。`surface` 为 `window` 时事件投给独立窗口里的页面，其余形态投给主窗内的页面。

`surface` 为 `background`（后台动作）时例外：**不打开任何界面、只投事件**，适合切换设置 / 切内容这类不弹窗的动作。分工是「扩展的独立窗存在就投独立窗里的页面，否则投主窗里的页面」，一条事件只投一处；**扩展一个页面都没有时事件丢弃**，宿主弹右下角通知「「X」未在运行」，不入队补投。所以 background 动作的回调不要假设界面可见——改完设置后 `list()` / `config.get()` 的状态要靠下次打开页面时自己回填。

```js
// 扩展自己的设置页：点「快捷键」框 → 录制 → 改键；冲突时把宿主的文案直接展示
const keyBox = document.getElementById('shortcut-key')
const stopRecord = window.xhub.shortcut.record((key) => {
  stopRecord()
  if (!key) return                       // Esc 取消
  window.xhub.shortcut.set('translate', key)
    .then((info) => { keyBox.textContent = info.effective_key || '未设置' })
    .catch((err) => { showError(err.message) })   // 「与「截图」快捷键冲突，请换一个组合」
})
keyBox.addEventListener('click', () => { /* 重新 record */ })

// 首次进入设置页：回填当前键与状态
const list = await window.xhub.shortcut.list()
for (const info of list) {
  if (info.state === 'conflict' || info.state === 'invalid') showWarning(info.reason)
}

// 页面里接快捷键触发
window.xhub.events.on('shortcut', ({ action, surface }) => {
  if (action === 'translate') startTranslate()
})
```

### 宿主数据 `data.*`（读写两套都已实装）


```js
// 笔记
await window.xhub.data.notes.list() / get(id) / create({ title }) / update({ id, title, content? }) / delete({ id })

// 待办
await window.xhub.data.todos.list() / get(id)
await window.xhub.data.todos.create({ title, parentId?, createdAt? })
await window.xhub.data.todos.update({ id, title, priority?, expectedVersion? })
await window.xhub.data.todos.toggle({ id, expectedVersion? })
await window.xhub.data.todos.delete({ id, expectedVersion? })
await window.xhub.data.todos.schedule({ id, dueAt?, remindAt?, expectedVersion? })  // 毫秒时间戳，null 清除

// 待办 v1（描述 / 置顶 / 周期 / 标签）
await window.xhub.data.todos.setDescription({ id, description, expectedVersion? })   // 轻量 Markdown 正文，最长 200 字（超限报 INVALID_ARGUMENT）
await window.xhub.data.todos.setPinned({ id, pinned, expectedVersion? })             // 置顶：脱离日期分组
await window.xhub.data.todos.setRepeat({ id, repeat, expectedVersion? })             // 周期规则，mode:'once' 取消
await window.xhub.data.todos.setTags({ id, tagIds })                                 // 全量替换该待办的标签
await window.xhub.data.todos.completeRecurring({ id, expectedVersion? })             // 周期「完成本轮」
await window.xhub.data.todos.undoRecurring({ id, expectedVersion? })                 // 撤销「完成本轮」
await window.xhub.data.todos.expandOccurrences({ fromMs, toMs })                     // → [{ todo_id, at_ms }]；区间上限 366 天，超了报 RECURRENCE_RANGE_TOO_LARGE，需分段查

// 待办标签（**与笔记标签 data.tags 是两套独立定义**，见 ADR 0010）
await window.xhub.data.todoTags.list() / links()                                     // 定义列表 / 全部待办-标签关联
await window.xhub.data.todoTags.create({ name, color? })                             // 同名返回既有（不覆盖颜色）
await window.xhub.data.todoTags.update({ id, name, color? }) / delete({ id })

// 便签（slot 1-2）
await window.xhub.data.stickies.list() / save({ slot, content?, expectedVersion? })   // upsert
await window.xhub.data.detachedStickies.list() / save({ slot, content?, expectedVersion? })  // 仅更新已脱离的浮窗便签

// 速达资源
await window.xhub.data.resources.list() / get(id)
await window.xhub.data.resources.create({ kind, name, target, category?, icon?, args? })
await window.xhub.data.resources.update({ id, kind, name, target, category?, icon?, args? })
await window.xhub.data.resources.delete({ id })

// 提示词
await window.xhub.data.snippets.list() / get(id) / create({ title, content? })
await window.xhub.data.snippets.update({ id, title, content? }) / delete({ id }) / togglePin({ id })

// 标签
await window.xhub.data.tags.list() / ofNote(noteId) / create({ name }) / delete({ id })
await window.xhub.data.tags.setNoteTags({ noteId, tagIds })   // 全量替换语义
```

**两条必须记住的语义**：

1. **`update` 是全量覆盖**——可省字段缺省会被写成空值（`notes.update` 不传 `content` 会清空正文）。**改前先 `get` 合并再提交**。
2. **乐观锁**：`todos` / `stickies` / `detachedStickies` 的写方法支持 `expectedVersion`（= 上次读到的 `version`）。与他人（含宿主 UI）并发修改冲突时 reject `VERSION_CONFLICT`；缺省不校验。

**周期待办（`setRepeat` / `completeRecurring`）三条语义**：

1. **规则只实现于宿主**（Rust `todo_recurrence.rs`）。扩展只负责收集参数落库、用 `expandOccurrences` 取展开结果渲染；**不要在前端重写一套规则**，否则与宿主日历/勾选行为漂移。
2. **勾选周期待办 = 「完成本轮」**：`due_at` 滚到下一个**未来**时刻（逾期不补历史）、`remind_at` 按同一偏移平移并重新武装、`repeat_done_count +1`、子待办全部复位；**不置 `done`**（周期条目永不进已完成列表）。规则用尽（`until` 越界 / `count` 用尽）时自动转回 `once` 并保留该行。
3. **`setRepeat` 要求该待办已有 `due_at`**：基准时刻取 `due_at` 的时分。没有截止时间的周期待办既算不出下一轮、也拒绝 `completeRecurring`，属于无效状态——先 `schedule` 设截止再 `setRepeat`。

**待办相关上限（超限直接报错，不静默截断）**：

1. **`expandOccurrences` 单次区间上限 366 天**：超限报 `RECURRENCE_RANGE_TOO_LARGE`（展开要迭代并全程持有数据库锁，宿主日历自己只查 42 天）。画长跨度日历请分段调用后合并。
2. **`setDescription` 正文上限 200 字**：超限报 `INVALID_ARGUMENT`。它是卡面/浮层展示的短说明，不是长文档——长内容请用笔记（`notes`）。

### 数据模型字段（snake_case）

- `Note { id, title, content, created_at, updated_at }`
- `Todo { id, title, done, priority(0/1/2), created_at, updated_at, completed_at, due_at, remind_at, parent_id, sort_order, version, description, pinned, repeat_mode, repeat_every, repeat_unit, repeat_weekdays, repeat_month_day, repeat_month_nth, repeat_end_mode, repeat_end_at, repeat_count, repeat_done_count, repeat_last_done_at }`
- `TodoTag { id, name, color, sort_order, created_at }`（`color: ''` = 用默认色，否则 `#rrggbb`）
- `TodoTagLink { todo_id, tag_id }`
- `TodoOccurrence { todo_id, at_ms }`（虚拟实例，不落库）
- `Resource { id, kind(app/web/file), name, target, category, icon, args, sort_order, last_launched_at, created_at, updated_at }`
- `Sticky / DetachedSticky { id, slot, content, version }`（Detached 另有 `x` / `y`）
- `Snippet { id, title, content, version }`
- `Tag { id, name }`（笔记标签；待办标签见 `TodoTag`）
- `ExtensionShortcutInfo { action_id, title, surface, shortcut, effective_key, customized, state, reason }`（扩展快捷键状态，见 `shortcut.*` 节）

## 未实现（planned，勿依赖）

`net.*`、`system.*`（`openUrl` / `openPath` / `openApp`）、`ui.toast`；
`fs.readText` / `fs.writeText` / `fs.readDir` / `fs.exists`（受控读写那一套——**与可用的 `fs.saveText` / `saveFile` / `saveAs` 不是一回事**）；
`data.usage.*`（已从宿主**移除**，AI 用量现在由扩展 `com.x-hub.token-stats` 自行读数据实现）。

## 判据：能不能用以运行期为准

`await window.xhub.runtime.info()` 返回的 **`capabilities`** 是宿主注册的真实能力表（`[{ namespace, method, permission }]`）。

- 扩展可据此探测能力并**优雅降级**；`manifest.requires` 就是用它做装前兼容校验。
- `xhub.d.ts` 里标 `@planned` 的只是提示。**两者冲突时以 capabilities 为准**，并把冲突反馈给宿主维护者。

## 编辑器补全：xhub.d.ts

本 skill 目录附带 **`xhub.d.ts`**（`window.xhub` 的完整 TypeScript 类型声明）。

- 把它连同扩展源码放进同一个项目，VS Code 就会给 `window.xhub.*` 补全、参数提示，并在方法上方显示「需 `data:read`」这类权限说明。
- 扩展**不需要 import 它**（`window.xhub` 由宿主注入），它只是给工具看的。
- 纯 JS 项目在项目根放一份 `jsconfig.json`：

```json
{ "compilerOptions": { "checkJs": false }, "include": ["xhub.d.ts", "**/*.js", "**/*.html"] }
```
