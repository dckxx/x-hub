/**
 * 待办导出 Excel（.xlsx）生成的重依赖层：exceljs 动态 import，不进待办视图主 chunk
 * （同 noteSheet 的分包口径；表格行的扁平化是 todoExport.ts 里零依赖的纯函数，单测直接加载 TS 源）。
 * 产出 base64 字符串过 IPC，由 Rust `export_todos_file` 解码落盘（与 export_note_sheet 同分工）。
 */
import type { CellValue as ExcelCellValue } from 'exceljs'
import type { TodoExportGroup, TodoExportMeta } from './todoExport'
import { TODO_SHEET_COLUMNS, buildTodosSheetRows } from './todoExport'

/** 列宽（字符宽，按 TODO_SHEET_COLUMNS 顺序）：标题/父待办留足，时间列按「2026年11月7日 18:00」的长度留足。
 *  ⚠️ 别写 9——exceljs 把 9 当默认列宽，等于默认值的列不会写进 <cols>（实测分组列 9 被静默丢弃） */
const COLUMN_WIDTHS = [8, 10, 42, 8, 36, 16, 20, 20, 20, 14, 18, 60]
/** 标题列（1-based）：父行加粗、子行按深度缩进都落在这一列 */
const TITLE_COL = TODO_SHEET_COLUMNS.indexOf('标题') + 1
/** 表头底色 / 已完成行标题色：导出文件脱离应用主题，取中性灰，亮暗 Excel 皮肤下都可读 */
const HEADER_FILL = 'FFF2F3F5'
const DONE_INK = 'FF8A8F98'

/** 与 noteSheet.bytesToBase64 同款（分块拼接防大数组展开爆栈）——不 import noteSheet，那会把 Univer 拉进本 chunk */
function bytesToBase64(bytes: Uint8Array): string {
  let binary = ''
  const chunk = 0x8000
  for (let i = 0; i < bytes.length; i += chunk) {
    binary += String.fromCharCode(...bytes.subarray(i, i + chunk))
  }
  return btoa(binary)
}

type ExcelModule = typeof import('exceljs')

/** 动态取 exceljs：Vite 对 CJS 互操作时命名导出挂在 default 上，ES 构建下直接是模块本身，两种都兜 */
async function loadExcelJS(): Promise<ExcelModule> {
  const mod = (await import('exceljs')) as ExcelModule & { default?: ExcelModule }
  return mod.default ?? mod
}

/**
 * 分组数据 → xlsx 字节的 base64。两张表：「待办」首行表头 + 冻结 + 自动筛选，每项信息独立成列；
 * 「导出说明」记范围 / 导出时刻 / 筛选口径 / 条数——离开应用后仍能看出这份文件是按什么口径导的。
 */
export async function buildTodosXlsxBase64(meta: TodoExportMeta, groups: TodoExportGroup[]): Promise<string> {
  const ExcelJS = await loadExcelJS()
  const wb = new ExcelJS.Workbook()
  wb.creator = 'x-hub'
  wb.created = new Date()

  const rows = buildTodosSheetRows(groups)
  const ws = wb.addWorksheet('待办', { views: [{ state: 'frozen', ySplit: 1 }] })

  const head = ws.getRow(1)
  TODO_SHEET_COLUMNS.forEach((name, c) => {
    head.getCell(c + 1).value = name
  })
  head.font = { bold: true }
  head.fill = { type: 'pattern', pattern: 'solid', fgColor: { argb: HEADER_FILL } }
  head.alignment = { vertical: 'middle' }

  rows.forEach((r, i) => {
    const row = ws.getRow(i + 2)
    r.cells.forEach((v, c) => {
      // 空串落成真正空单元格：筛选器里归「空白」，不会出现一个叫「」的伪值
      row.getCell(c + 1).value = (v === '' ? null : v) as ExcelCellValue
    })
    row.alignment = { vertical: 'top' }
    const title = row.getCell(TITLE_COL)
    // 父子关系在标题列的视觉：父行加粗、子行单元格原生缩进（Excel 的 indent，
    // 不往文字里塞空格或树形符号——复制/筛选拿到的仍是干净标题）；与「层级」「父待办」两列三处同指
    if (r.depth === 0) title.font = { bold: true }
    else title.alignment = { vertical: 'top', indent: Math.min(r.depth, 4) }
    // 已完成行标题删除线 + 灰字：与 Markdown 的 [x] 同一个「做完」信号，扫一眼就能分开两类
    if (r.cells[0] === '已完成') {
      title.font = { ...(r.depth === 0 ? { bold: true } : {}), strike: true, color: { argb: DONE_INK } }
    }
    row.getCell(TODO_SHEET_COLUMNS.length).alignment = { vertical: 'top', wrapText: true }
  })
  TODO_SHEET_COLUMNS.forEach((_, c) => {
    ws.getColumn(c + 1).width = COLUMN_WIDTHS[c]
  })
  if (rows.length > 0) {
    ws.autoFilter = { from: { row: 1, column: 1 }, to: { row: rows.length + 1, column: TODO_SHEET_COLUMNS.length } }
  }

  const topTotal = groups.reduce((n, g) => n + g.items.length, 0)
  const info = wb.addWorksheet('导出说明')
  info.getColumn(1).width = 14
  info.getColumn(2).width = 72
  const infoRows: Array<[string, string | number]> = [
    ['范围', meta.scope],
    ['导出时刻', meta.time],
    ['筛选口径', meta.filters.length ? meta.filters.join(' · ') : '无'],
    ['条数', topTotal],
    ['行数（含子待办）', rows.length],
  ]
  infoRows.forEach(([k, v], i) => {
    const row = info.getRow(i + 1)
    row.getCell(1).value = k
    row.getCell(1).font = { bold: true }
    row.getCell(2).value = v
  })

  const buf = await wb.xlsx.writeBuffer()
  return bytesToBase64(new Uint8Array(buf as unknown as ArrayBuffer))
}
