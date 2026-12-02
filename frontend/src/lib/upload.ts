import { ApiError, IDEMPOTENCY_HEADER, OWNER_HEADER, discardUpload, responseError, uploadStatus, type UploadStatus } from '@/lib/api'
import { byteCount, type DraftEntry, type Expiry, type OwnedShare } from '@/lib/shares'

export type Transfer = { loaded: number; total: number; percent: number } & (
  | { phase: 'uploading'; bytesPerSecond: number | null }
  | { phase: 'saving' }
)

const SPEED_SAMPLE_MS = 500

export function newRetryKey(time: number) {
  const bytes = crypto.getRandomValues(new Uint8Array(16))
  bytes[6] = (bytes[6] & 15) | 64
  bytes[8] = (bytes[8] & 63) | 128
  const hex = Array.from(bytes, (byte) => byte.toString(16).padStart(2, '0')).join('')
  const uuid = [hex.slice(0, 8), hex.slice(8, 12), hex.slice(12, 16), hex.slice(16, 20), hex.slice(20)].join('-')
  return `${time}-${uuid}`
}

const unreadableReceipt = () => new ApiError(
  'Could not read the upload confirmation.', 'upload_confirmation_unreadable', true,
)

function isFileReceipt(value: unknown): value is OwnedShare {
  if (!value || typeof value !== 'object') return false
  const share = value as Partial<OwnedShare>
  return share.kind === 'files' && typeof share.id === 'string' && typeof share.title === 'string'
    && typeof share.url === 'string' && /^https?:\/\//.test(share.url)
}

export function sendFiles(ownerId: string, key: string, title: string, expiresIn: Expiry, entries: DraftEntry[], onTransfer: (transfer: Transfer) => void) {
  const body = new FormData()
  const manifest = entries.map(({ path, blob }, index) => blob
    ? { path, kind: 'file', part: `file-${index}`, size: blob.size }
    : { path, kind: 'directory' })
  body.append('manifest', JSON.stringify({ title, expiresIn, entries: manifest }))
  entries.forEach(({ blob }, index) => { if (blob) body.append(`file-${index}`, blob, 'file') })

  const xhr = new XMLHttpRequest()
  const estimate = byteCount(entries)
  let sample: { loaded: number; time: number } | undefined
  let bytesPerSecond: number | null = null
  const outcome = new Promise<OwnedShare>((resolve, reject) => {
    xhr.upload.addEventListener('progress', (event) => {
      const time = performance.now()
      if (!sample) {
        sample = { loaded: event.loaded, time }
      } else if (time - sample.time >= SPEED_SAMPLE_MS) {
        const rate = (event.loaded - sample.loaded) * 1000 / (time - sample.time)
        bytesPerSecond = bytesPerSecond === null ? rate : (bytesPerSecond + rate) / 2
        sample = { loaded: event.loaded, time }
      }
      const total = event.lengthComputable ? event.total : Math.max(event.loaded, estimate)
      const percent = total ? Math.min(99, Math.floor(event.loaded / total * 100)) : 0
      onTransfer({ phase: 'uploading', loaded: event.loaded, total, percent, bytesPerSecond })
    })
    xhr.upload.addEventListener('load', (event) => {
      onTransfer({ phase: 'saving', loaded: event.loaded, total: event.loaded, percent: 100 })
    })
    xhr.addEventListener('load', () => {
      if (xhr.status >= 200 && xhr.status < 300) {
        if (isFileReceipt(xhr.response)) resolve(xhr.response)
        else reject(unreadableReceipt())
      } else {
        reject(responseError(xhr.status, xhr.response))
      }
    })
    xhr.addEventListener('abort', () => reject(new ApiError('Upload canceled.', 'upload_canceled', true)))
    xhr.addEventListener('error', () => reject(new ApiError('Connection interrupted.', 'network_error', true)))
    xhr.addEventListener('timeout', () => reject(new ApiError('The upload timed out.', 'upload_timeout', true)))
    xhr.open('POST', '/api/shares/files')
    xhr.setRequestHeader(OWNER_HEADER, ownerId)
    xhr.setRequestHeader(IDEMPOTENCY_HEADER, key)
    xhr.responseType = 'json'
    xhr.timeout = 32 * 60 * 1000
    xhr.send(body)
  })
  return { outcome, cancel: () => xhr.abort() }
}

function validateUploadStatus(status: UploadStatus): UploadStatus {
  if (status?.state === 'committed') {
    if (!isFileReceipt(status.share)) throw unreadableReceipt()
  } else if (!['receiving', 'failed', 'missing', 'revoked', 'expired'].includes(status?.state)) {
    throw unreadableReceipt()
  }
  return status
}

async function readUploadStatus(ownerId: string, key: string, signal: AbortSignal) {
  const status = await uploadStatus(ownerId, key, AbortSignal.any([signal, AbortSignal.timeout(4000)]))
  return validateUploadStatus(status)
}

export async function discardUploadStatus(ownerId: string, key: string, signal: AbortSignal) {
  const status = await discardUpload(ownerId, key, AbortSignal.any([signal, AbortSignal.timeout(10_000)]))
  return validateUploadStatus(status)
}

function abortableDelay(ms: number, signal: AbortSignal) {
  if (signal.aborted) return Promise.reject(signal.reason)
  return new Promise<void>((resolve, reject) => {
    const onAbort = () => {
      clearTimeout(timer)
      reject(signal.reason)
    }
    const timer = setTimeout(() => {
      signal.removeEventListener('abort', onAbort)
      resolve()
    }, ms)
    signal.addEventListener('abort', onAbort, { once: true })
  })
}

export async function reconcileUpload(ownerId: string, key: string, signal: AbortSignal): Promise<UploadStatus> {
  let status = await readUploadStatus(ownerId, key, signal)
  for (const [index, delay] of [200, 400, 800].entries()) {
    if (status.state !== 'receiving' && !(index === 0 && status.state === 'missing')) break
    await abortableDelay(delay, signal)
    status = await readUploadStatus(ownerId, key, signal)
  }
  return status
}
