import { caseFold } from 'unicode-case-folding'

export type DraftEntry = { path: string; blob?: Blob }
export type ShareEntry = { id: string; path: string; kind: 'file' | 'directory'; size: number }

export const languages = {
  text: 'Plain text',
  bash: 'Shell',
  css: 'CSS',
  html: 'HTML',
  javascript: 'JavaScript',
  json: 'JSON',
  markdown: 'Markdown',
  python: 'Python',
  sql: 'SQL',
  typescript: 'TypeScript',
  yaml: 'YAML',
} as const

export type Language = keyof typeof languages

export const expiries = {
  '1h': '1 hour',
  '1d': '1 day',
  '7d': '7 days',
  '30d': '30 days',
  never: 'Never',
} as const

export type Expiry = keyof typeof expiries

type ShareInfo = {
  id: string
  title: string
  createdAt: number
  fileCount: number
  totalBytes: number
  lineCount: number
  hasFolders: boolean
  expiresAt: number | null
}
export type OwnedShare = ShareInfo & {
  kind: 'files' | 'paste'
  url: string
  expiresInMs: number | null
  openCount: number
  lastOpenedAt: number | null
}
export type FileShare = ShareInfo & { kind: 'files'; entries: ShareEntry[] }
export type PasteShare = ShareInfo & { kind: 'paste'; text: string; language: Language }
export type PublicShare = FileShare | PasteShare
export type Limits = { maxFileBytes: number; maxEntries: number; maxPasteBytes: number }

export const byteCount = (entries: DraftEntry[]) =>
  entries.reduce((sum, entry) => sum + (entry.blob?.size ?? 0), 0)

export function openLabel(count: number) {
  return count + (count === 1 ? ' open' : ' opens')
}

export function fileLabel(count: number) {
  return count + (count === 1 ? ' file' : ' files')
}

export function lineLabel(count: number) {
  return count + (count === 1 ? ' line' : ' lines')
}

const sizeFormatter = new Intl.NumberFormat(undefined, { maximumFractionDigits: 1 })
const dateFormatter = new Intl.DateTimeFormat(undefined, { month: 'short', day: 'numeric' })
const SIZE_UNITS = ['KiB', 'MiB', 'GiB', 'TiB'] as const

export function formatSize(bytes: number) {
  if (bytes < 1024) return bytes + ' B'
  let value = bytes
  let unit = 0
  while (value >= 1024 && unit < SIZE_UNITS.length) {
    value /= 1024
    unit++
  }
  if (Math.round(value * 10) >= 10_240 && unit < SIZE_UNITS.length) {
    value /= 1024
    unit++
  }
  return sizeFormatter.format(value) + ' ' + SIZE_UNITS[unit - 1]
}

type PasteIndex = { count: number; end: number; starts: number[] }

export function indexPaste(text: string, linesPerPage = Infinity): PasteIndex {
  let end = text.length
  if (text.endsWith('\r\n')) end -= 2
  else if (text.endsWith('\n')) end -= 1

  const starts = [0]
  let count = text.length ? 1 : 0
  for (let offset = 0; offset < end; offset++) {
    const char = text.charCodeAt(offset)
    if (char !== 13 && char !== 10) continue
    if (char === 13 && offset + 1 < end && text.charCodeAt(offset + 1) === 10) offset++
    if (count % linesPerPage === 0) starts.push(offset + 1)
    count++
  }
  return { count, end, starts }
}

export function pastePage(text: string, index: PasteIndex, page: number) {
  const next = index.starts[page + 1]
  const lines = text.slice(index.starts[page], next ?? index.end).split(/\r\n|\r|\n/)
  if (next !== undefined) lines.pop()
  return lines
}

export function relativeDate(createdAt: number, now = Date.now()) {
  const minutes = Math.max(0, Math.floor((now - createdAt) / 60_000))
  if (minutes === 0) return 'Just now'
  if (minutes < 60) return minutes + 'm ago'
  if (minutes < 1440) return Math.floor(minutes / 60) + 'h ago'
  if (minutes < 10080) return Math.floor(minutes / 1440) + 'd ago'
  return dateFormatter.format(createdAt)
}

/** Time left before a share expires, rounded to the nearest unit, or null once it has passed. */
export function expiresIn(expiresAt: number, now = Date.now()) {
  const remaining = expiresAt - now
  if (remaining <= 0) return null
  const minutes = Math.max(1, Math.round(remaining / 60_000))
  if (minutes < 60) return `in ${minutes}m`
  const hours = Math.round(remaining / 3_600_000)
  if (hours < 24) return `in ${hours}h`
  return `in ${Math.round(remaining / 86_400_000)}d`
}

export const expiresSoon = (expiresAt: number, now = Date.now()) => expiresAt - now < 86_400_000

export function scheduleExpiry(remaining: number, callback: () => void) {
  const deadline = performance.now() + remaining
  let timer: ReturnType<typeof setTimeout>
  function schedule() {
    // The browser's delay limit is shorter than the longest expiry preset.
    const delay = Math.min(Math.max(0, deadline - performance.now()), 2_147_483_647)
    timer = setTimeout(() => {
      if (performance.now() < deadline) schedule()
      else callback()
    }, delay)
  }
  schedule()
  return () => clearTimeout(timer)
}

function isReservedStem(segment: string) {
  const stem = segment.split('.')[0].replace(/ +$/, '').replace(/[a-z]/g, (char) => char.toUpperCase())
  return /^(CON|PRN|AUX|NUL|CONIN\$|CONOUT\$|(COM|LPT)[0-9¹²³])$/.test(stem)
}

export function pasteFilename(title: string) {
  const clean = title.trim().replace(/[\\/:<>"|?*]+/g, '-').replace(/^[. ]+|[. ]+$/g, '')
  if (!clean) return 'paste.txt'
  const safe = isReservedStem(clean) ? `paste-${clean}` : clean
  return safe.includes('.') ? safe : safe + '.txt'
}

export function downloadBlob(blob: Blob, name: string) {
  const url = URL.createObjectURL(blob)
  const link = document.createElement('a')
  link.href = url
  link.download = name
  link.click()
  window.setTimeout(() => URL.revokeObjectURL(url), 10_000)
}

export function filesToEntries(files: FileList | File[], limit: number): DraftEntry[] {
  if (files.length > limit) throw new Error(`Choose up to ${limit} files and folders per share.`)
  return Array.from(files, fileToEntry)
}

function fileToEntry(file: File): DraftEntry {
  return { path: file.webkitRelativePath || file.name, blob: file }
}

async function readEntry(entry: FileSystemEntry, entries: DraftEntry[], limit: number) {
  if (entries.length >= limit) throw new Error(`Choose up to ${limit} files and folders per share.`)
  const path = entry.fullPath.replace(/^\/+/, '')
  if (entry.isFile) {
    const file = await new Promise<File>((resolve, reject) =>
      (entry as FileSystemFileEntry).file(resolve, reject),
    )
    entries.push({ path, blob: file })
    return
  }
  if (typeof (entry as FileSystemDirectoryEntry).createReader !== 'function') return
  entries.push({ path })
  const reader = (entry as FileSystemDirectoryEntry).createReader()
  while (true) {
    const batch = await new Promise<FileSystemEntry[]>((resolve, reject) =>
      reader.readEntries(resolve, reject),
    )
    if (!batch.length) return
    for (const child of batch) await readEntry(child, entries, limit)
  }
}

export async function droppedEntries(transfer: DataTransfer, limit: number): Promise<DraftEntry[]> {
  const roots = Array.from(transfer.items)
    .filter((item) => item.kind === 'file')
    .map((item) => item.webkitGetAsEntry?.() ?? item.getAsFile())
    .filter((root) => root !== null)
  if (!roots.length) return filesToEntries(transfer.files, limit)
  const entries: DraftEntry[] = []
  for (const root of roots) {
    if ('fullPath' in root) {
      await readEntry(root, entries, limit)
    } else {
      if (entries.length >= limit) throw new Error(`Choose up to ${limit} files and folders per share.`)
      entries.push(fileToEntry(root))
    }
  }
  return entries
}

export function parentPaths(path: string) {
  const parents: string[] = []
  for (let split = path.lastIndexOf('/'); split > 0; split = path.lastIndexOf('/', split - 1)) {
    parents.push(path.slice(0, split))
  }
  return parents
}

function utf8MultibyteWidth(text: string, index: number, code: number) {
  if (code < 0x800) return 2
  return code >= 0xd800 && code <= 0xdbff && text.codePointAt(index)! > 0xffff ? 4 : 3
}

export function utf8Bytes(text: string) {
  let bytes = 0
  for (let i = 0; i < text.length; i++) {
    const code = text.charCodeAt(i)
    if (code < 0x80) {
      bytes++
      continue
    }
    const width = utf8MultibyteWidth(text, i, code)
    bytes += width
    if (width === 4) i++
  }
  return bytes
}

export function pasteStats(text: string) {
  let end = text.length
  if (text.endsWith('\r\n')) end -= 2
  else if (text.endsWith('\n')) end -= 1

  let bytes = 0
  let lines = text.length ? 1 : 0
  for (let i = 0; i < text.length; i++) {
    const code = text.charCodeAt(i)
    if (code < 0x80) {
      bytes++
      if (i < end && (code === 10 || code === 13)) {
        if (code === 13 && i + 1 < end && text.charCodeAt(i + 1) === 10) {
          bytes++
          i++
        }
        lines++
      }
      continue
    }
    const width = utf8MultibyteWidth(text, i, code)
    bytes += width
    if (width === 4) i++
  }
  return { bytes, lines }
}

export function validateTitle(title: string): string {
  const trimmed = title.trim()
  if (Array.from(trimmed).length > 120 || /\p{Cc}/u.test(trimmed)) {
    return 'Use a share name of up to 120 characters without control characters.'
  }
  return ''
}

export const portablePathKey = (path: string) => caseFold(path.normalize('NFD')).normalize('NFD')

export function isPortablePathSegment(segment: string): boolean {
  return Boolean(segment) && utf8Bytes(segment) <= 255 && !/[. ]$/.test(segment)
    && !/[\\/:<>"|?*\p{Cc}]/u.test(segment) && !isReservedStem(segment)
}

export function validateSelection(entries: DraftEntry[], limits: Limits): string {
  const paths = new Map<string, string>()
  const declared = new Map<string, boolean>()
  const folders = new Set<string>()
  const register = (candidate: string) => {
    const key = portablePathKey(candidate)
    const previous = paths.get(key)
    if (previous !== undefined && previous !== candidate) {
      return `“${candidate}” conflicts with “${previous}” when extracting a ZIP. Rename one of them.`
    }
    paths.set(key, candidate)
    return ''
  }
  let total = 0
  for (const { path, blob } of entries) {
    const segments = path.split('/')
    const invalid = utf8Bytes(path) > 1024 || segments.length > 64 || segments.some((segment) => !isPortablePathSegment(segment))
    if (invalid) return `Rename “${path}”. The path contains an unsupported name or is too long.`
    const isFile = Boolean(blob)
    if (declared.has(path)) return `“${path}” is already in use. Remove one of the duplicate items.`
    const parents = parentPaths(path)
    const blockingFile = parents.find((parent) => declared.get(parent) === true)
    if (blockingFile) return `A file is blocking “${blockingFile}”. Rename or remove one of them.`
    if (isFile && folders.has(path)) return `A file is blocking “${path}”. Rename or remove one of them.`
    declared.set(path, isFile)
    total += blob?.size ?? 0
    if (total > limits.maxFileBytes) return `“${path}” takes this share over the ${formatSize(limits.maxFileBytes)} limit.`
    if (!folders.has(path)) {
      const conflict = register(path)
      if (conflict) return conflict
      if (!isFile) folders.add(path)
    }
    for (const parent of parents) {
      if (folders.has(parent)) break
      const conflict = register(parent)
      if (conflict) return conflict
      folders.add(parent)
    }
    if (paths.size > limits.maxEntries) return `“${path}” takes this share over the limit of ${limits.maxEntries.toLocaleString()} files and folders.`
  }
  return ''
}
