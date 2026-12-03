import type { Expiry, Language, Limits, OwnedShare, PublicShare } from '@/lib/shares'

export class ApiError extends Error {
  code: string
  retryable: boolean

  constructor(message: string, code: string, retryable = false, path?: string) {
    super(path ? `${message} Affected path: “${path}”` : message)
    this.code = code
    this.retryable = retryable
  }
}

type ErrorPayload = { message?: string; code?: string; retryable?: boolean; path?: string }

export const SESSION_RECHECK = 'binbin-session-recheck'
export const OWNER_HEADER = 'x-binbin-owner'
export const IDEMPOTENCY_HEADER = 'Idempotency-Key'

export function responseError(status: number, body: ErrorPayload | null, recheck = true) {
  const message = status === 413 ? 'The request exceeds the server limit.' : 'The server could not complete the request.'
  const error = new ApiError(body?.message ?? message, body?.code ?? 'request_failed',
    body?.retryable ?? (status === 408 || status === 429 || status >= 500), body?.path)
  if (recheck && (error.code === 'sign_in_required' || error.code === 'session_changed')) {
    window.dispatchEvent(new Event(SESSION_RECHECK))
  }
  return error
}

async function fetchResponse(path: string, options?: RequestInit) {
  const response = await fetch('/api' + path, { ...options, cache: 'no-store' }).catch((error: unknown) => {
    if (options?.signal?.aborted) throw error
    throw new ApiError('Could not reach Binbin. Check your connection and try again.', 'network_error', true)
  })
  if (!response.ok) {
    const body = await response.json().catch(() => null)
    options?.signal?.throwIfAborted()
    throw responseError(response.status, body, path !== '/session')
  }
  return response
}

async function request<T>(path: string, options?: RequestInit): Promise<T> {
  const response = await fetchResponse(path, options)
  if (response.status === 204) return undefined as T
  return response.json().catch((error: unknown) => {
    if (options?.signal?.aborted) throw error
    throw new ApiError('The server returned an unreadable response.', 'invalid_response', true)
  })
}

function jsonOptions(method: 'POST' | 'PATCH', body?: unknown, ownerId?: string) {
  const headers = new Headers()
  if (ownerId) headers.set(OWNER_HEADER, ownerId)
  if (body !== undefined) headers.set('Content-Type', 'application/json')
  return { method, headers, body: JSON.stringify(body) }
}

export type Session = { userId: string; username: string; limits: Limits; serverNow: () => number }
export type SharePage = { items: OwnedShare[]; total: number; next: string | null; nextExpiryInMs: number | null; serverTime: number }
export type ShareSort = 'newest' | 'oldest' | 'name-asc' | 'name-desc' | 'expiring-soon' | 'last-opened' | 'most-opened'
export type UploadStatus =
  | { state: 'committed'; share: OwnedShare }
  | { state: 'receiving' | 'failed' | 'missing' | 'revoked' | 'expired' }

function isHttpUrl(value: unknown): boolean {
  if (typeof value !== 'string' || !/^https?:\/\//.test(value)) return false
  try {
    return Boolean(new URL(value).hostname)
  } catch {
    return false
  }
}

export function isShareReceipt(value: unknown, kind: OwnedShare['kind']): value is OwnedShare {
  if (!value || typeof value !== 'object') return false
  const share = value as Partial<OwnedShare>
  return share.kind === kind && typeof share.id === 'string' && typeof share.title === 'string'
    && isHttpUrl(share.url)
    && typeof share.createdAt === 'number' && typeof share.fileCount === 'number'
    && typeof share.totalBytes === 'number' && typeof share.lineCount === 'number'
    && typeof share.hasFolders === 'boolean' && typeof share.openCount === 'number'
    && (share.expiresAt === null || typeof share.expiresAt === 'number')
    && (share.expiresInMs === null || typeof share.expiresInMs === 'number')
    && (share.lastOpenedAt === null || typeof share.lastOpenedAt === 'number')
}

export async function loadSession(signal?: AbortSignal): Promise<Session> {
  const { serverTime = Date.now(), ...session } = await request<
    Omit<Session, 'serverNow'> & { serverTime?: number }
  >('/session', { signal })
  const receivedAt = performance.now()
  return { ...session, serverNow: () => Math.floor(serverTime + (performance.now() - receivedAt)) }
}
export async function login(username: string, password: string) {
  const response = await fetchResponse('/login', jsonOptions('POST', { username, password }))
  // The cookie is set in the response headers. A later session check tells the
  // workspace which account actually won if more than one tab signs in.
  void response.body?.cancel().catch(() => undefined)
}

export const logout = (ownerId: string) => request<void>('/logout', jsonOptions('POST', undefined, ownerId))
export function listShares(ownerId: string, query: string, kind: string, sort: ShareSort, before: string | null, signal: AbortSignal) {
  const params = new URLSearchParams({ q: query.trim() })
  if (kind !== 'all') params.set('kind', kind)
  if (sort !== 'newest') params.set('sort', sort)
  if (before) params.set('before', before)
  return request<SharePage>('/shares?' + params, { headers: { [OWNER_HEADER]: ownerId }, signal })
}
export async function createPaste(ownerId: string, key: string, title: string, text: string, language: Language, expiresIn: Expiry, signal: AbortSignal) {
  const options = jsonOptions('POST', { title, text, language, expiresIn }, ownerId)
  options.headers.set(IDEMPOTENCY_HEADER, key)
  const share = await request<unknown>('/shares/pastes', { ...options, signal })
  if (!isShareReceipt(share, 'paste')) {
    throw new ApiError('Could not read the paste confirmation. Try again.', 'paste_confirmation_unreadable', true)
  }
  return share
}
export const getOwnedShare = (ownerId: string, id: string, signal: AbortSignal) =>
  request<OwnedShare>('/shares/' + encodeURIComponent(id), { headers: { [OWNER_HEADER]: ownerId }, signal })
export type ShareChanges = { title?: string; expiresIn?: Expiry }
export const updateShare = (ownerId: string, id: string, changes: ShareChanges) =>
  request<OwnedShare>('/shares/' + encodeURIComponent(id), jsonOptions('PATCH', changes, ownerId))
export async function deleteShare(ownerId: string, id: string) {
  try {
    await request<void>('/shares/' + encodeURIComponent(id), { method: 'DELETE', headers: { [OWNER_HEADER]: ownerId } })
  } catch (error) {
    // A previous attempt can commit before its response reaches the browser.
    if (!(error instanceof ApiError && error.code === 'share_not_found')) throw error
  }
}
export const publicShare = (token: string, signal?: AbortSignal) => request<PublicShare>('/public/shares/' + encodeURIComponent(token), { signal })
export const uploadStatus = (ownerId: string, key: string, signal?: AbortSignal) => request<UploadStatus>('/uploads/' + encodeURIComponent(key), { headers: { [OWNER_HEADER]: ownerId }, signal })
export const discardUpload = (ownerId: string, key: string, signal: AbortSignal) =>
  request<UploadStatus>('/uploads/' + encodeURIComponent(key) + '/discard', { ...jsonOptions('POST', undefined, ownerId), signal })
export const fileHref = (token: string, entry: string, download = false) =>
  `/api/public/shares/${encodeURIComponent(token)}/files/${encodeURIComponent(entry)}${download ? '?download=1' : ''}`
export const rawHref = (token: string) => `/s/${encodeURIComponent(token)}/raw`
export const zipHref = (token: string) => `/api/public/shares/${encodeURIComponent(token)}/archive.zip`
