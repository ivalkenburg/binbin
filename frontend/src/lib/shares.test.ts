import { describe, expect, it, vi } from 'vitest'
import {
  droppedEntries, expiresIn, expiresSoon, fileLabel, filesToEntries, formatSize, indexPaste, isPortablePathSegment, lineLabel, openLabel, parentPaths,
  pasteFilename, pastePage, pasteStats, relativeDate, scheduleExpiry, utf8Bytes, validateSelection, validateTitle,
} from './shares'
import { newRetryKey } from './retry-key'

const limits = { maxFileBytes: 4, maxEntries: 3, maxPasteBytes: 4 }

describe('draft validation', () => {
  it('counts UTF-8 bytes accurately across ASCII, multibyte, emoji, and lone surrogates', () => {
    const encoder = new TextEncoder()
    for (const sample of ['', 'abc', 'é', '子é', '😀🎉', 'a😀b', '\uD800', '\uDC00', '\uD800a', 'a\uD800', 'a\r\nb\rc\n', 'first\n\r']) {
      expect(utf8Bytes(sample)).toBe(encoder.encode(sample).length)
      expect(pasteStats(sample)).toEqual({
        bytes: utf8Bytes(sample),
        lines: indexPaste(sample).count,
      })
    }
    const text = 'first\r\nsecond\rthird\n'
    expect(pastePage(text, indexPaste(text), 0)).toEqual(['first', 'second', 'third'])
  })

  it('counts inferred parent directories once and describes the affected path', () => {
    expect(validateSelection([{ path: 'kit/a' }, { path: 'kit/b' }], limits)).toBe('')
    expect(validateSelection([{ path: 'kit/a/b/c' }], limits)).toContain('kit/a/b/c')
  })

  it('rejects unsafe paths, Windows reserved names, and oversized files without rejecting Unicode', () => {
    const roomy = { maxFileBytes: 1024, maxEntries: 100, maxPasteBytes: 1024 }
    expect(validateSelection([{ path: 'kit/子.txt', blob: new Blob(['text']) }], limits)).toBe('')
    expect(validateSelection([{ path: '../escape' }], limits)).toContain('../escape')
    expect(validateSelection([{ path: 'big.txt', blob: new Blob(['large']) }], limits)).toContain('4 B')
    expect(validateSelection([{ path: 'conın$' }], roomy)).toBe('')
    for (const bad of [
      'CON',
      'folder/NUL.txt',
      'COM1.tar.gz',
      'LPT³.doc',
      'aux .txt',
      'trailing.',
      'trailing ',
      'bad\x07name',
      'a/'.repeat(64) + 'end',
      'x'.repeat(256),
      'a/'.repeat(513) + 'b',
    ]) {
      expect(validateSelection([{ path: bad }], roomy), bad).toContain('Rename')
    }
  })

  it('rejects exact duplicates and file-vs-folder conflicts', () => {
    const roomy = { maxFileBytes: 1024, maxEntries: 10, maxPasteBytes: 1024 }
    expect(validateSelection([
      { path: 'dup.txt', blob: new Blob(['a']) },
      { path: 'dup.txt', blob: new Blob(['b']) },
    ], roomy)).toContain('already in use')
    expect(validateSelection([
      { path: 'parent', blob: new Blob(['a']) },
      { path: 'parent/child.txt', blob: new Blob(['b']) },
    ], roomy)).toContain('blocking')
    expect(validateSelection([
      { path: 'parent/child.txt', blob: new Blob(['b']) },
      { path: 'parent', blob: new Blob(['a']) },
    ], roomy)).toContain('blocking')
  })

  it('accepts only portable single path segments', () => {
    for (const valid of ['photo.png', 'Über.txt', '😀', '.env', 'con1', 'x'.repeat(255)]) {
      expect(isPortablePathSegment(valid), valid).toBe(true)
    }
    for (const invalid of ['', 'a/b', 'a\\b', 'name.', 'name ', 'a:b', 'tab\t', 'NUL.txt', 'lpt¹', 'x'.repeat(256), 'é'.repeat(128)]) {
      expect(isPortablePathSegment(invalid), invalid).toBe(false)
    }
  })

  it('flags case and normalization collisions before creating an archive', () => {
    const portableLimits = { ...limits, maxEntries: 10 }
    expect(validateSelection([{ path: 'Kit/one' }, { path: 'kit/two' }], portableLimits)).toContain('“kit” conflicts with “Kit”')
    expect(validateSelection([{ path: 'é.txt' }, { path: 'e\u0301.txt' }], portableLimits)).toContain('conflicts')
    expect(validateSelection([{ path: 'ß.txt' }, { path: 'ẞ.txt' }], portableLimits)).toContain('conflicts')
  })

  it('validates share titles by Unicode scalar values and rejects control characters', () => {
    expect(validateTitle('')).toBe('')
    expect(validateTitle('  ' + '📁'.repeat(120) + '  ')).toBe('')
    expect(validateTitle('📁'.repeat(121))).toContain('up to 120 characters')
    expect(validateTitle('bad\x07title')).toContain('control characters')
  })

  it('assigns a timestamp and independent random identity to each draft', () => {
    const time = 1_800_000_000_000
    const key = newRetryKey(time)
    expect(key).toMatch(/^\d{13}-[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/)
    expect(key.startsWith(`${time}-`)).toBe(true)
    expect(newRetryKey(time)).not.toBe(key)
  })
})

describe('formatting and path helpers', () => {
  it('formats byte sizes cleanly across binary units', () => {
    expect(formatSize(0)).toBe('0 B')
    expect(formatSize(1023)).toBe('1023 B')
    expect(formatSize(1024)).toBe('1 KiB')
    expect(formatSize(1536)).toBe('1.5 KiB')
    expect(formatSize(1024 ** 2 - 1)).toBe('1 MiB')
    expect(formatSize(1024 ** 2)).toBe('1 MiB')
    expect(formatSize(1024 ** 3 - 1)).toBe('1 GiB')
    expect(formatSize(1024 ** 3)).toBe('1 GiB')
    expect(formatSize(1024 ** 4)).toBe('1 TiB')
  })

  it('formats file counts, parent paths, and paste download names', () => {
    expect(fileLabel(0)).toBe('0 files')
    expect(fileLabel(1)).toBe('1 file')
    expect(fileLabel(2)).toBe('2 files')
    expect(openLabel(0)).toBe('0 opens')
    expect(openLabel(1)).toBe('1 open')
    expect(openLabel(2)).toBe('2 opens')
    expect(lineLabel(1)).toBe('1 line')
    expect(lineLabel(3)).toBe('3 lines')
    expect(parentPaths('root.txt')).toEqual([])
    expect(parentPaths('a/b/c.txt')).toEqual(['a/b', 'a'])
    expect(pasteFilename('notes')).toBe('notes.txt')
    expect(pasteFilename('config.yaml')).toBe('config.yaml')
    expect(pasteFilename('dir/sub\\file')).toBe('dir-sub-file.txt')
    expect(pasteFilename('meeting 10:30?')).toBe('meeting 10-30-.txt')
    expect(pasteFilename('...')).toBe('paste.txt')
    expect(pasteFilename(' . . . ')).toBe('paste.txt')
    expect(pasteFilename('  .hidden.  ')).toBe('hidden.txt')
    expect(pasteFilename('CON')).toBe('paste-CON.txt')
    expect(pasteFilename('nul.txt')).toBe('paste-nul.txt')
    expect(pasteFilename('LPT³')).toBe('paste-LPT³.txt')
  })

  it('formats relative dates across ranges', () => {
    const now = Date.UTC(2026, 5, 15, 12, 0, 0)
    vi.spyOn(Date, 'now').mockReturnValue(now)
    try {
      expect(relativeDate(now + 60_000)).toBe('Just now')
      expect(relativeDate(now - 30_000)).toBe('Just now')
      expect(relativeDate(now - 5 * 60_000)).toBe('5m ago')
      expect(relativeDate(now - 2 * 3_600_000)).toBe('2h ago')
      expect(relativeDate(now - 3 * 86_400_000)).toBe('3d ago')
      expect(relativeDate(now - 10 * 86_400_000)).toMatch(/Jun/)
    } finally {
      vi.restoreAllMocks()
    }
  })

  it('converts File arrays to entries and enforces entry limits', () => {
    const a = new File(['a'], 'a.txt')
    const b = new File(['b'], 'b.txt')
    Object.defineProperty(b, 'webkitRelativePath', { value: 'folder/b.txt' })
    expect(filesToEntries([a, b], 2)).toEqual([
      { path: 'a.txt', blob: a },
      { path: 'folder/b.txt', blob: b },
    ])
    expect(() => filesToEntries([a, b], 1)).toThrow('Choose up to 1 files and folders per share.')
  })

  it('reads nested dropped directories across readEntries batches and falls back to files', async () => {
    const fileA = new File(['alpha'], 'a.txt')
    const fileB = new File(['beta'], 'b.txt')
    const fileEntry = (fullPath: string, file: File) => ({
      fullPath,
      isFile: true,
      isDirectory: false,
      file: (resolve: (value: File) => void) => resolve(file),
    })
    const dirEntry = (fullPath: string, batches: unknown[][]) => ({
      fullPath,
      isFile: false,
      isDirectory: true,
      createReader: () => {
        let step = 0
        return {
          readEntries: (resolve: (value: unknown[]) => void) => resolve(batches[step++] ?? []),
        }
      },
    })
    const root = dirEntry('/kit', [
      [fileEntry('/kit/a.txt', fileA)],
      [dirEntry('/kit/empty', []), fileEntry('/kit/b.txt', fileB)],
      [],
    ])
    const plainFile = new File(['plain'], 'plain.txt')
    const transfer = {
      items: [{ kind: 'file', webkitGetAsEntry: () => root }, { kind: 'file', getAsFile: () => plainFile }],
      files: [plainFile],
    } as unknown as DataTransfer
    expect(await droppedEntries(transfer, 10)).toEqual([
      { path: 'kit' },
      { path: 'kit/a.txt', blob: fileA },
      { path: 'kit/empty' },
      { path: 'kit/b.txt', blob: fileB },
      { path: 'plain.txt', blob: plainFile },
    ])
    await expect(droppedEntries(transfer, 2)).rejects.toThrow('Choose up to 2 files and folders per share.')
    await expect(droppedEntries(transfer, 4)).rejects.toThrow('Choose up to 4 files and folders per share.')

    const fallbackTransfer = {
      items: [],
      files: [fileA],
    } as unknown as DataTransfer
    expect(await droppedEntries(fallbackTransfer, 10)).toEqual([
      { path: 'a.txt', blob: fileA },
    ])
  })
})

describe('paste pagination', () => {
  it('indexes every page of a large mixed-newline paste', () => {
    const content = 'alpha\r\nbeta\rgamma\n'.repeat(10_000) + 'last\r\n'
    const index = indexPaste(content, 1000)
    expect(index.count).toBe(30_001)
    expect(index.starts).toHaveLength(31)
    expect(pastePage(content, index, 1)).toHaveLength(1000)
    expect(pastePage(content, index, 1)[0]).toBe('beta')
    expect(pastePage(content, index, 30)).toEqual(['last'])
  })

  it('preserves empty lines and a final lone carriage return', () => {
    const content = 'first\n\r'
    const index = indexPaste(content, 1)
    expect(index.count).toBe(3)
    expect(pastePage(content, index, 0)).toEqual(['first'])
    expect(pastePage(content, index, 1)).toEqual([''])
    expect(pastePage(content, index, 2)).toEqual([''])
  })
})

describe('expiresIn', () => {
  const now = Date.UTC(2026, 0, 1)
  it('rounds the remaining time to the nearest unit', () => {
    expect(expiresIn(now + 1, now)).toBe('in 1m')
    expect(expiresIn(now + 58 * 60_000 + 29_999, now)).toBe('in 58m')
    expect(expiresIn(now + 58 * 60_000 + 30_000, now)).toBe('in 59m')
    expect(expiresIn(now + 59 * 60_000, now)).toBe('in 59m')
    expect(expiresIn(now + 90 * 60_000 - 1, now)).toBe('in 1h')
    expect(expiresIn(now + 90 * 60_000, now)).toBe('in 2h')
    expect(expiresIn(now + 36 * 3_600_000 - 1, now)).toBe('in 1d')
    expect(expiresIn(now + 36 * 3_600_000, now)).toBe('in 2d')
    expect(expiresIn(now + 7 * 86_400_000, now)).toBe('in 7d')
    expect(expiresIn(now + 30 * 86_400_000 - 120_000, now)).toBe('in 30d')
    expect(expiresIn(now + 23 * 3_600_000 + 50 * 60_000, now)).toBe('in 1d')
    expect(expiresIn(now, now)).toBeNull()
  })

  it('flags shares that expire within a day', () => {
    expect(expiresSoon(now + 86_399_000, now)).toBe(true)
    expect(expiresSoon(now + 86_400_000, now)).toBe(false)
  })
})

it('waits for the full thirty-day expiry even when it exceeds one timer delay', () => {
  vi.useFakeTimers()
  try {
    const lifetime = 30 * 86_400_000
    const expired = vi.fn()
    const cancel = scheduleExpiry(lifetime, expired)
    vi.advanceTimersByTime(lifetime - 1)
    expect(expired).not.toHaveBeenCalled()
    vi.advanceTimersByTime(1)
    expect(expired).toHaveBeenCalledOnce()
    cancel()
  } finally {
    vi.useRealTimers()
  }
})
