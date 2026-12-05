import { afterEach, describe, expect, it, vi } from 'vitest'
import {
  ApiError, OWNER_HEADER, SESSION_RECHECK, createPaste, deleteShare, fileHref, isShareReceipt, listShares, loadSession, logout,
  rawHref, responseError, zipHref,
} from './api'
import { discardUploadStatus, reconcileUpload, sendFiles, type Transfer } from './upload'

const validShare = {
  id: '1234567890abcdef1234567890abcdef',
  title: 'Bundle',
  kind: 'files' as const,
  createdAt: 1_700_000_000_000,
  fileCount: 1,
  totalBytes: 5,
  lineCount: 0,
  hasFolders: false,
  expiresAt: null,
  expiresInMs: null,
  openCount: 0,
  lastOpenedAt: null,
  url: 'https://binbin.test/s/token-123',
}

afterEach(() => {
  vi.unstubAllGlobals()
  vi.useRealTimers()
})

describe('api helpers', () => {
  it('builds encoded public download links', () => {
    expect(fileHref('tok/1', 'ent?2')).toBe('/api/public/shares/tok%2F1/files/ent%3F2')
    expect(fileHref('tok/1', 'ent?2', true)).toBe('/api/public/shares/tok%2F1/files/ent%3F2?download=1')
    expect(rawHref('tok/1')).toBe('/s/tok%2F1/raw')
    expect(zipHref('tok/1')).toBe('/api/public/shares/tok%2F1/archive.zip')
  })

  it('maps HTTP statuses, paths, retryability, and session recheck events', () => {
    const dispatched: string[] = []
    vi.stubGlobal('window', {
      dispatchEvent: (event: Event) => {
        dispatched.push(event.type)
        return true
      },
    })

    const tooLarge = responseError(413, null)
    expect(tooLarge).toBeInstanceOf(ApiError)
    expect(tooLarge.message).toContain('server limit')
    expect(tooLarge.retryable).toBe(false)

    const transient = responseError(503, null)
    expect(transient.retryable).toBe(true)

    const withPath = responseError(400, { code: 'invalid_request', message: 'Bad file.', path: 'a/b.txt' })
    expect(withPath.message).toBe('Bad file. Affected path: “a/b.txt”')

    responseError(401, { code: 'sign_in_required', message: 'Sign in.' }, true)
    responseError(409, { code: 'session_changed', message: 'Changed.' }, true)
    responseError(401, { code: 'sign_in_required', message: 'Sign in.' }, false)
    expect(dispatched).toEqual([SESSION_RECHECK, SESSION_RECHECK])
  })

  it('wraps malformed JSON on 200 OK in a retryable ApiError', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => new Response('<html>oops</html>', { status: 200 })))
    await expect(loadSession()).rejects.toMatchObject({
      code: 'invalid_response',
      retryable: true,
      message: 'The server returned an unreadable response.',
    })
  })

  it('handles network errors, aborts, 204 responses, and idempotent delete', async () => {
    vi.stubGlobal('fetch', vi.fn(async () => { throw new TypeError('Failed to fetch') }))
    await expect(loadSession()).rejects.toMatchObject({ code: 'network_error', retryable: true })

    const controller = new AbortController()
    const abortError = new DOMException('Aborted', 'AbortError')
    vi.stubGlobal('fetch', vi.fn(async () => {
      controller.abort(abortError)
      throw abortError
    }))
    await expect(loadSession(controller.signal)).rejects.toBe(abortError)

    vi.stubGlobal('fetch', vi.fn(async () => new Response(null, { status: 204 })))
    await expect(logout('owner-1')).resolves.toBeUndefined()

    vi.stubGlobal('fetch', vi.fn(async () => new Response(
      JSON.stringify({ code: 'share_not_found', message: 'Missing.' }),
      { status: 404, headers: { 'Content-Type': 'application/json' } },
    )))
    await expect(deleteShare('owner-1', 'share-1')).resolves.toBeUndefined()

    vi.stubGlobal('fetch', vi.fn(async () => new Response(
      JSON.stringify({ code: 'storage_unavailable', message: 'Busy.', retryable: true }),
      { status: 503, headers: { 'Content-Type': 'application/json' } },
    )))
    await expect(deleteShare('owner-1', 'share-1')).rejects.toMatchObject({
      code: 'storage_unavailable',
      retryable: true,
    })
  })

  it('omits default list options and sends the owner header', async () => {
    const fetch = vi.fn(async () => Response.json({ items: [], total: 0, next: null, nextExpiryInMs: null, serverTime: 1 }))
    vi.stubGlobal('fetch', fetch)
    const signal = new AbortController().signal
    await listShares('owner-1', '  notes ', 'all', 'newest', null, signal)
    await listShares('owner-1', '', 'paste', 'name-desc', 'bmFtZQ:abc', signal)
    const calls = fetch.mock.calls as unknown as [string, RequestInit][]
    expect(calls.map(([url]) => url)).toEqual([
      '/api/shares?q=notes',
      '/api/shares?q=&kind=paste&sort=name-desc&before=bmFtZQ%3Aabc',
    ])
    expect(new Headers(calls[0][1].headers).get(OWNER_HEADER)).toBe('owner-1')
  })

  it('accepts only complete share receipts of the expected kind', () => {
    expect(isShareReceipt(validShare, 'files')).toBe(true)
    expect(isShareReceipt({ ...validShare, expiresAt: 1, expiresInMs: 0, lastOpenedAt: 2 }, 'files')).toBe(true)
    expect(isShareReceipt(validShare, 'paste')).toBe(false)
    for (const broken of [
      null,
      'share',
      { ...validShare, url: 'javascript:alert(1)' },
      { ...validShare, url: 'https://' },
      { ...validShare, openCount: undefined },
      { ...validShare, expiresAt: '1' },
      { ...validShare, lastOpenedAt: undefined },
    ]) {
      expect(isShareReceipt(broken, 'files')).toBe(false)
    }
  })

  it('rejects a paste confirmation that is not a paste receipt', async () => {
    const fetch = vi.fn(async () => Response.json(validShare, { status: 201 }))
    vi.stubGlobal('fetch', fetch)
    await expect(createPaste('owner-1', 'key-1', '', 'text', 'text', 'never', new AbortController().signal))
      .rejects.toMatchObject({ code: 'paste_confirmation_unreadable', retryable: true })
    const [, options] = fetch.mock.calls[0] as unknown as [string, RequestInit]
    expect(new Headers(options.headers).get('Idempotency-Key')).toBe('key-1')

    vi.stubGlobal('fetch', vi.fn(async () => Response.json({ ...validShare, kind: 'paste' }, { status: 201 })))
    await expect(createPaste('owner-1', 'key-1', '', 'text', 'text', 'never', new AbortController().signal))
      .resolves.toMatchObject({ kind: 'paste' })
  })
})

describe('upload reconciliation and discard validation', () => {
  function mockFetch(responses: unknown[]) {
    let call = 0
    vi.stubGlobal('fetch', vi.fn(async () => {
      const payload = responses[Math.min(call++, responses.length - 1)]
      return new Response(JSON.stringify(payload), {
        status: 200,
        headers: { 'Content-Type': 'application/json' },
      })
    }))
  }

  it('polls while receiving and resolves once committed', async () => {
    vi.useFakeTimers()
    mockFetch([{ state: 'receiving' }, { state: 'committed', share: validShare }])
    const pending = reconcileUpload('owner-1', 'key-1', new AbortController().signal)
    await vi.advanceTimersByTimeAsync(200)
    await expect(pending).resolves.toEqual({ state: 'committed', share: validShare })
    expect(fetch).toHaveBeenCalledTimes(2)
  })

  it('retries once on missing before stopping', async () => {
    vi.useFakeTimers()
    mockFetch([{ state: 'missing' }, { state: 'missing' }])
    const pending = reconcileUpload('owner-1', 'key-1', new AbortController().signal)
    await vi.advanceTimersByTimeAsync(200)
    await expect(pending).resolves.toEqual({ state: 'missing' })
    expect(fetch).toHaveBeenCalledTimes(2)
  })

  it('aborts immediately during backoff without waiting for the timer', async () => {
    vi.useFakeTimers()
    mockFetch([{ state: 'receiving' }])
    const controller = new AbortController()
    const pending = reconcileUpload('owner-1', 'key-1', controller.signal)
    const outcome = pending.catch((error: unknown) => error)
    await vi.advanceTimersByTimeAsync(0)
    expect(vi.getTimerCount()).toBe(1)
    controller.abort(new Error('canceled'))
    const error = await outcome
    expect(error).toBeInstanceOf(Error)
    expect((error as Error).message).toBe('canceled')
    expect(vi.getTimerCount()).toBe(0)
    expect(fetch).toHaveBeenCalledTimes(1)
  })

  it('rejects malformed committed receipts on reconcile and discard', async () => {
    mockFetch([{ state: 'committed', share: { ...validShare, url: 'javascript:alert(1)' } }])
    await expect(reconcileUpload('owner-1', 'key-1', new AbortController().signal))
      .rejects.toMatchObject({ code: 'upload_confirmation_unreadable', retryable: true })

    mockFetch([{ state: 'unexpected' }])
    await expect(discardUploadStatus('owner-1', 'key-1', new AbortController().signal))
      .rejects.toMatchObject({ code: 'upload_confirmation_unreadable', retryable: true })

    mockFetch([{ state: 'revoked' }])
    await expect(discardUploadStatus('owner-1', 'key-1', new AbortController().signal))
      .resolves.toEqual({ state: 'revoked' })
  })
})

describe('sendFiles', () => {
  it('builds multipart data, reports progress, and handles upload outcomes without URL.canParse', async () => {
    vi.useFakeTimers({ toFake: ['performance'] })
    const NativeURL = URL
    vi.stubGlobal('URL', function URL(value: string) { return new NativeURL(value) })
    const instances: FakeXHR[] = []
    class FakeXHR {
      upload = new EventTarget()
      private listeners = new EventTarget()
      status = 0
      response: unknown = null
      responseType = ''
      timeout = 0
      headers = new Map<string, string>()
      body: FormData | null = null
      aborted = false

      constructor() { instances.push(this) }
      addEventListener(type: string, fn: EventListenerOrEventListenerObject) { this.listeners.addEventListener(type, fn) }
      dispatch(type: string) { this.listeners.dispatchEvent(new Event(type)) }
      open() {}
      setRequestHeader(name: string, value: string) { this.headers.set(name, value) }
      send(body: FormData) { this.body = body }
      abort() { this.aborted = true; this.dispatch('abort') }
    }
    vi.stubGlobal('XMLHttpRequest', FakeXHR)

    const transfers: Transfer[] = []
    const first = sendFiles(
      'owner-1',
      'key-1',
      'Bundle',
      '7d',
      [{ path: 'empty-dir' }, { path: 'a.txt', blob: new Blob(['hello']) }],
      (transfer) => transfers.push(transfer),
    )
    const xhr = instances[0]
    expect(xhr.headers.get('x-binbin-owner')).toBe('owner-1')
    expect(xhr.headers.get('Idempotency-Key')).toBe('key-1')
    expect(JSON.parse(String(xhr.body?.get('manifest')))).toEqual({
      title: 'Bundle',
      expiresIn: '7d',
      entries: [
        { path: 'empty-dir', kind: 'directory' },
        { path: 'a.txt', kind: 'file', part: 'file-1', size: 5 },
      ],
    })
    expect(xhr.body?.get('file-1')).toBeInstanceOf(Blob)

    const report = (loaded: number) => {
      xhr.upload.dispatchEvent(Object.assign(new Event('progress'), { lengthComputable: true, loaded, total: 40 }))
    }
    report(5)
    vi.advanceTimersByTime(250)
    report(7)
    vi.advanceTimersByTime(250)
    report(10)
    vi.advanceTimersByTime(500)
    report(25)
    xhr.upload.dispatchEvent(Object.assign(new Event('load'), { loaded: 40 }))
    xhr.status = 201
    xhr.response = validShare
    xhr.dispatch('load')

    await expect(first.outcome).resolves.toEqual(validShare)
    expect(transfers).toEqual([
      { phase: 'uploading', loaded: 5, total: 40, percent: 12, bytesPerSecond: null },
      { phase: 'uploading', loaded: 7, total: 40, percent: 17, bytesPerSecond: null },
      { phase: 'uploading', loaded: 10, total: 40, percent: 25, bytesPerSecond: 10 },
      { phase: 'uploading', loaded: 25, total: 40, percent: 62, bytesPerSecond: 20 },
      { phase: 'saving', loaded: 40, total: 40, percent: 100 },
    ])

    const canceled = sendFiles('owner-1', 'key-2', '', 'never', [{ path: 'a.txt', blob: new Blob(['x']) }], () => {})
    canceled.cancel()
    await expect(canceled.outcome).rejects.toMatchObject({ code: 'upload_canceled', retryable: true })

    const timedOut = sendFiles('owner-1', 'key-3', '', 'never', [{ path: 'a.txt', blob: new Blob(['x']) }], () => {})
    instances[2].dispatch('timeout')
    await expect(timedOut.outcome).rejects.toMatchObject({ code: 'upload_timeout', retryable: true })

    const estimated: Transfer[] = []
    const malformed = sendFiles('owner-1', 'key-4', '', 'never', [{ path: 'a.txt', blob: new Blob(['hello']) }], (t) => estimated.push(t))
    instances[3].upload.dispatchEvent(Object.assign(new Event('progress'), { lengthComputable: false, loaded: 2, total: 0 }))
    expect(estimated).toEqual([{ phase: 'uploading', loaded: 2, total: 5, percent: 40, bytesPerSecond: null }])
    instances[3].status = 201
    instances[3].response = { kind: 'paste' }
    instances[3].dispatch('load')
    await expect(malformed.outcome).rejects.toMatchObject({ code: 'upload_confirmation_unreadable', retryable: true })

    const rejected = sendFiles('owner-1', 'key-5', '', 'never', [{ path: 'a.txt', blob: new Blob(['x']) }], () => {})
    instances[4].status = 413
    instances[4].response = { code: 'limit_exceeded', message: 'Too large.', retryable: false }
    instances[4].dispatch('load')
    await expect(rejected.outcome).rejects.toMatchObject({ code: 'limit_exceeded', retryable: false })

    const errored = sendFiles('owner-1', 'key-6', '', 'never', [{ path: 'a.txt', blob: new Blob(['x']) }], () => {})
    instances[5].dispatch('error')
    await expect(errored.outcome).rejects.toMatchObject({ code: 'network_error', retryable: true })
  })
})
