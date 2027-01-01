/**
 * 待办视图「一键导出」的纯函数层：Markdown 组装 + Excel 表格行扁平化。
 * 输入是视图层（TodoView）按导出弹窗选项（内容/年月/范围/标签）过滤好的结构化数据，
 * Markdown 负责排版（分组标题 + 复选框清单 + 元信息圆括号 + 子待办缩进），
 * 表格行负责把同一份数据摊成「每项信息独立一列」的二维表（exceljs 落盘在 todoExportSheet.ts）。
 * 零依赖（同 markdownBeautify 的单测口径，node --test 直接加载 TS 源），
 * Todo 相关类型与格式化（dueBadge/repeatLabel…）留在视图层组装成 badges 字符串。
 */

export interface TodoExportItem {
  title: string
  done: boolean
  /** 圆括号内的元信息片段（截止/完成时间/优先级/周期），按传入顺序以「 · 」连接 */
  badges: string[]
  /** 标签名，导出为「#名字」追加在 badges 之后 */
  tagNames: string[]
  /** 子待办（递归缩进两格，同款复选框语法） */
  children: TodoExportItem[]
  /** 描述（轻量 Markdown 原文；空串/纯空白省略，逐行缩进两格承接在条目下） */
  description?: string

  // ---- 结构化列（仅 Excel 导出读；Markdown 只读 badges，两处文案在视图层同源组装）----
  /** 创建时间绝对文案 `YYYY年M月D日 HH:MM`；解析失败省略 */
  createdAt?: string
  /** 截止时间绝对文案；无截止省略 */
  dueAt?: string
  /** 完成时间绝对文案；未完成或时间缺失省略 */
  completedAt?: string
  /** 四象限文案：四档全写（含「不重要不紧急」——独立成列后不必像行内徽标那样省略第四档） */
  quadrant?: string
  /** 周期文案（含结束条件）；非周期待办省略 */
  repeat?: string
}

export interface TodoExportGroup {
  label: string
  items: TodoExportItem[]
}

export interface TodoExportMeta {
  /** H1 范围名：今天 / 本周 / 本月 / 全部 */
  scope: string
  /** 导出时刻文案，如「2026年11月7日 14:30」 */
  time: string
  /** 筛选维度描述片段（未完成/已完成、标签：…、年月）；空数组 = 无补充说明 */
  filters: string[]
}

/** 导出格式：markdown 默认；excel 每项信息独立成列，便于筛选统计（弹窗与分流共用） */
export type TodoExportFormat = 'markdown' | 'excel'

export const TODO_EXPORT_FORMATS: ReadonlyArray<{ value: TodoExportFormat; label: string; desc: string }> = [
  { value: 'markdown', label: 'Markdown（.md）', desc: '复选框清单，任何文本编辑器都能直接阅读' },
  { value: 'excel', label: 'Excel（.xlsx）', desc: '每项信息独立成列，可用 Excel / WPS 筛选、排序、统计' },
]

/** Excel 导出的列顺序（buildTodosSheetRows 的 cells 与 todoExportSheet 的列宽/样式按此索引对应） */
export const TODO_SHEET_COLUMNS = [
  '状态',
  '分组',
  '标题',
  '层级',
  '父待办',
  '标签',
  '创建时间',
  '截止时间',
  '完成时间',
  '优先级',
  '周期',
  '描述',
] as const

/** Excel 的一行数据：cells 与 TODO_SHEET_COLUMNS 对齐；depth 供 Excel 层做标题缩进/父行加粗（0 = 顶级） */
export interface TodoSheetRow {
  cells: string[]
  depth: number
}

/**
 * 分组数据 → 行数组（不含表头）。子待办紧随父行，分组沿用所属顶级待办的分组
 * （子待办自身不进时间桶，与 Markdown 缩进清单同一阅读顺序）。
 * 父子关系靠三处标识同时可辨（2026-12-30 反馈「层级标识不明显」）：层级列写「顶级 / 子待办」、
 * 父待办列直接写父标题（按父筛子）、depth 交给 Excel 层做标题单元格原生缩进（不往文字里塞空格或树形符号，
 * 复制/筛选不受污染）。缺失信息留空串而不是「无」——空串在筛选器里就是「空白」，不混进任何值。
 */
export function buildTodosSheetRows(groups: TodoExportGroup[]): TodoSheetRow[] {
  const rows: TodoSheetRow[] = []
  const push = (item: TodoExportItem, group: string, depth: number, parentTitle: string) => {
    rows.push({
      depth,
      cells: [
        item.done ? '已完成' : '未完成',
        group,
        item.title.trim(),
        depth === 0 ? '顶级' : '子待办',
        parentTitle,
        item.tagNames.join('、'),
        item.createdAt ?? '',
        item.dueAt ?? '',
        item.completedAt ?? '',
        item.quadrant ?? '',
        item.repeat ?? '',
        (item.description ?? '').trim(),
      ],
    })
    for (const c of item.children) push(c, group, depth + 1, item.title.trim())
  }
  for (const g of groups) for (const item of g.items) push(item, g.label, 0, '')
  return rows
}

/** 单条待办 → 行数组（含描述与子待办）。depth 决定缩进档，顶级为 0 */
function itemLines(item: TodoExportItem, depth: number): string[] {
  const indent = '  '.repeat(depth)
  // 排版口径：时间/优先级/周期留在标题后的圆括号里（一个视觉单元），
  // 标签移出括号、以 #hashtag 跟在行尾——分类语义独立，阅读器里也可点击跳转
  const badge = item.badges.length ? `（${item.badges.join(' · ')}）` : ''
  const tags = item.tagNames.length ? ` ${item.tagNames.map((n) => `#${n}`).join(' ')}` : ''
  const head = `${indent}- [${item.done ? 'x' : ' '}] ${item.title.trim()}${badge}${tags}`
  const lines = [head]
  const desc = (item.description ?? '').trim()
  if (desc) {
    // 空一行再按「条目内容缩进档」（比标记深一档）承接，渲染器里才是独立段落
    //（否则会被吞进条目所在行的同一段文字）
    lines.push('')
    const bodyIndent = '  '.repeat(depth + 1)
    for (const l of desc.split('\n')) lines.push(`${bodyIndent}${l.trimEnd()}`)
  }
  for (const c of item.children) lines.push(...itemLines(c, depth + 1))
  return lines
}

/** 组装整份 Markdown。条目为空时输出头部 + 空态说明（按钮置灰是常态防线，这里只兜底） */
export function buildTodosMarkdown(meta: TodoExportMeta, groups: TodoExportGroup[]): string {
  const total = groups.reduce((n, g) => n + g.items.length, 0)
  const filters = meta.filters.length ? ` · ${meta.filters.join(' · ')}` : ''
  const lines: string[] = [
    `# 待办导出 · ${meta.scope}`,
    '',
    `> ${meta.time} 导出${filters} · 共 ${total} 条`,
  ]
  for (const g of groups) {
    if (!g.items.length) continue
    lines.push('', `## ${g.label}（${g.items.length} 条）`, '')
    for (const item of g.items) lines.push(...itemLines(item, 0))
  }
  if (!total) lines.push('', '（当前筛选下没有待办）')
  return `${lines.join('\n')}\n`
}
