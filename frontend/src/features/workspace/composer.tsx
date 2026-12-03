import { useCallback, useEffect, useEffectEvent, useMemo, useRef, useState, type DragEvent, type FormEvent } from 'react'
import {
  ArrowUpFromLine, Check, ChevronDown, ChevronUp, Clock, Code2, Copy, ExternalLink,
  File, Folder, Link2, Pencil, Plus, UploadCloud, X,
} from 'lucide-react'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Progress } from '@/components/ui/progress'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import { Tabs, TabsContent, TabsList, TabsTrigger } from '@/components/ui/tabs'
import { Textarea } from '@/components/ui/textarea'
import {
  byteCount, droppedEntries, expiries, fileLabel, filesToEntries, formatSize, isPortablePathSegment, languages, parentPaths,
  pasteStats, portablePathKey, validateSelection, validateTitle, type DraftEntry, type Expiry, type Language, type Limits, type OwnedShare,
} from '@/lib/shares'
import { ApiError, createPaste } from '@/lib/api'
import { discardUploadStatus, reconcileUpload, sendFiles, type Transfer } from '@/lib/upload'
import { newRetryKey } from '@/lib/retry-key'

type ComposerProps = {
  ownerId: string
  limits: Limits
  serverNow: () => number
  created: OwnedShare | null
  onCreate: (share: OwnedShare) => void
  onDismissReceipt: () => void
  copyLink: (share: OwnedShare) => Promise<boolean>
}

type Interruption = {
  message: string
  action: 'retry' | 'check' | 'edit'
  neutral: boolean
  keepDraft?: boolean
}

type SelectedEntry = DraftEntry & { pasted?: true }

const transferLabel = (phase: Transfer['phase'] | undefined, checking: boolean) =>
  checking ? 'Checking upload status…' : phase === 'saving' ? 'Saving share…' : 'Uploading files…'

function stagedEntries(entries: SelectedEntry[]) {
  const foldersWithChildren = new Set(entries.flatMap(({ path }) => parentPaths(path)))
  return entries.filter((entry) => entry.blob || !foldersWithChildren.has(entry.path))
}

function rootNames(entries: SelectedEntry[]) {
  return new Set(entries.map(({ path }) => portablePathKey(path.split('/')[0])))
}

function clipboardEntries(images: File[], entries: SelectedEntry[]): SelectedEntry[] {
  const taken = rootNames(entries)
  return images.map((blob) => {
    const subtype = /^image\/([a-z0-9-]+)/i.exec(blob.type)?.[1] ?? 'img'
    const extension = subtype === 'jpeg' ? 'jpg' : subtype
    const fallback = `image.${extension}`
    const name = isPortablePathSegment(blob.name) ? blob.name : fallback
    const dot = name.lastIndexOf('.')
    const stem = dot > 0 ? name.slice(0, dot) : name
    const suffix = dot > 0 ? name.slice(dot) : ''
    let path = name
    for (let count = 2; taken.has(portablePathKey(path)); count++) {
      path = `${stem}-${count}${suffix}`
      if (!isPortablePathSegment(path)) path = `image-${count}.${extension}`
    }
    taken.add(portablePathKey(path))
    return { path, blob, pasted: true }
  })
}

export function Composer({ ownerId, limits, serverNow, created, onCreate, onDismissReceipt, copyLink }: ComposerProps) {
  const [mode, setMode] = useState('files')
  const [tabPointerFocus, setTabPointerFocus] = useState(false)
  const [entries, setEntries] = useState<SelectedEntry[]>([])
  const [rename, setRename] = useState<{ path: string; name: string; error?: string } | null>(null)
  const [clipboardNotice, setClipboardNotice] = useState('')
  const [paste, setPaste] = useState('')
  const [language, setLanguage] = useState<Language>('text')
  const [fileTitle, setFileTitle] = useState('')
  const [pasteTitle, setPasteTitle] = useState('')
  const [expiry, setExpiry] = useState<Expiry>('never')
  const [dragging, setDragging] = useState(false)
  const [reading, setReading] = useState(false)
  const [transfer, setTransfer] = useState<Transfer | null>(null)
  const [interruption, setInterruption] = useState<Interruption | null>(null)
  const [checking, setChecking] = useState(false)
  const [savingPaste, setSavingPaste] = useState(false)
  const [copied, setCopied] = useState(false)
  const [expanded, setExpanded] = useState(false)
  const [error, setError] = useState('')
  const fileInput = useRef<HTMLInputElement>(null)
  const form = useRef<HTMLFormElement>(null)
  const focusRename = useRef<string>(null)
  const folderInput = useRef<HTMLInputElement>(null)
  const titleInput = useRef<HTMLInputElement>(null)
  const focusDraft = useRef(false)
  const receiptHeading = useRef<HTMLHeadingElement>(null)
  const retryButton = useRef<HTMLButtonElement>(null)
  const cancelButton = useRef<HTMLButtonElement>(null)
  const retryKey = useRef<string>(null)
  const pasteRetryKey = useRef<string>(null)
  const cancelUpload = useRef<() => void>(null)
  const activeOperation = useRef<AbortController>(null)
  const filesTab = useRef<HTMLButtonElement>(null)
  const dragDepth = useRef(0)
  const readingFiles = useRef(false)
  const transferring = transfer !== null
  const busy = transferring || checking || savingPaste
  const draftLocked = busy || interruption?.action === 'check' || interruption?.keepDraft === true
  const fileValidation = useMemo(() => validateSelection(entries, limits), [entries, limits])
  const { bytes: pasteBytes, lines: pasteCount } = useMemo(() => pasteStats(paste), [paste])
  const titleValidation = validateTitle(mode === 'files' ? fileTitle : pasteTitle)
  const validation = titleValidation || (mode === 'files' ? fileValidation
    : pasteBytes > limits.maxPasteBytes ? `The paste exceeds ${formatSize(limits.maxPasteBytes)}.` : '')
  const setFolderInput = useCallback((element: HTMLInputElement | null) => {
    folderInput.current = element
    element?.setAttribute('webkitdirectory', '')
  }, [])
  const { staged, selectionLabel, selectedBytes } = useMemo(() => {
    const staged = stagedEntries(entries)
    const count = entries.filter((entry) => entry.blob).length
    const emptyFolders = staged.length - count
    const selectionLabel = emptyFolders
      ? [count ? fileLabel(count) : '', `${emptyFolders} empty ${emptyFolders === 1 ? 'folder' : 'folders'}`].filter(Boolean).join(' · ')
      : fileLabel(count)
    return { staged, selectionLabel, selectedBytes: byteCount(entries) }
  }, [entries])
  const visibleItems = expanded ? staged : staged.slice(0, 3)
  const createdId = created?.id

  const pasteImage = useEffectEvent((event: ClipboardEvent) => {
    if (created || mode !== 'files' || draftLocked || readingFiles.current || activeOperation.current) return
    const target = event.target
    if (!(target instanceof Element) || (target !== document.body && !form.current?.contains(target))) return
    if (target.closest('input, textarea, select, [contenteditable]') || event.defaultPrevented) return
    const clipboard = event.clipboardData
    if (!clipboard) return
    const files = clipboard.files.length ? Array.from(clipboard.files)
      : Array.from(clipboard.items, (item) => item.getAsFile()).filter((file) => file !== null)
    const images = files.filter(({ type }) => /^image\/.+/.test(type))
    if (!images.length) return
    event.preventDefault()
    const next = clipboardEntries(images, entries)
    addEntries(next)
    if (staged.length + next.length > 3) setExpanded(true)
    setClipboardNotice(next.length === 1 ? `Added ${next[0].path}.` : `Added ${fileLabel(next.length)} from the clipboard.`)
  })

  useEffect(() => {
    const onPaste = (event: ClipboardEvent) => pasteImage(event)
    document.addEventListener('paste', onPaste)
    return () => document.removeEventListener('paste', onPaste)
  }, [])

  useEffect(() => {
    if (!transferring) return
    const warnBeforeUnload = (event: BeforeUnloadEvent) => {
      event.preventDefault()
    }
    window.addEventListener('beforeunload', warnBeforeUnload)
    return () => window.removeEventListener('beforeunload', warnBeforeUnload)
  }, [transferring])

  useEffect(() => {
    if (createdId) receiptHeading.current?.focus()
  }, [createdId])

  useEffect(() => {
    if (interruption && interruption.action !== 'edit') retryButton.current?.focus()
  }, [interruption])

  useEffect(() => {
    if (!draftLocked && focusDraft.current) {
      focusDraft.current = false
      titleInput.current?.focus()
    }
  }, [draftLocked])

  useEffect(() => () => {
    activeOperation.current?.abort()
    cancelUpload.current?.()
  }, [])

  function draftEdited() {
    onDismissReceipt()
    retryKey.current = null
    setInterruption(null)
    setError('')
  }

  function pasteEdited() {
    onDismissReceipt()
    pasteRetryKey.current = null
    setError('')
  }

  function addEntries(next: SelectedEntry[]) {
    setError('')
    if (!next.length) {
      setError('No files were found. Choose files or another folder.')
      return
    }
    const byPath = new Map(entries.map((entry) => [entry.path, entry]))
    const folders = new Set(entries.flatMap(({ path }) => parentPaths(path)))
    const conflicts: string[] = []
    for (const entry of next) {
      const existing = byPath.get(entry.path)
      if (existing && !existing.blob && !entry.blob) continue
      const parents = parentPaths(entry.path)
      if (existing || (entry.blob && folders.has(entry.path)) || parents.some((path) => byPath.get(path)?.blob)) {
        conflicts.push(entry.path)
        continue
      }
      byPath.set(entry.path, entry)
      for (const parent of parents) folders.add(parent)
    }
    if (byPath.size > entries.length) {
      draftEdited()
      setEntries(Array.from(byPath.values()))
    }
    if (conflicts.length === 1) {
      setError(`The path “${conflicts[0]}” is already in use. Remove the conflicting item before adding a replacement.`)
    } else if (conflicts.length > 1) {
      setError(`${conflicts.length} items have paths already in use. Remove the conflicting items before adding replacements.`)
    }
  }

  async function handleDrop(event: DragEvent) {
    event.preventDefault()
    dragDepth.current = 0
    setDragging(false)
    if (draftLocked || readingFiles.current || activeOperation.current) return
    onDismissReceipt()
    readingFiles.current = true
    setReading(true)
    try {
      addEntries(await droppedEntries(event.dataTransfer, limits.maxEntries))
    } catch (error) {
      setError(error instanceof Error ? error.message : 'Some dropped files could not be read. Try the file or folder picker.')
    } finally {
      readingFiles.current = false
      setReading(false)
    }
  }

  function removeEntry(path: string) {
    draftEdited()
    if (rename?.path === path) setRename(null)
    const next = entries.filter((entry) => entry.path !== path)
    setEntries(next)
    if (stagedEntries(next).length <= 3) setExpanded(false)
  }

  function closeRename(path: string) {
    focusRename.current = path
    setRename(null)
  }

  function saveName() {
    if (!rename || draftLocked || readingFiles.current || activeOperation.current) return
    const { name, path } = rename
    if (name === path) {
      closeRename(path)
      return
    }
    if (!isPortablePathSegment(name)) {
      setRename({ ...rename, error: 'Enter a valid filename without slashes or unsupported characters.' })
      return
    }
    if (rootNames(entries.filter((entry) => entry.path !== path)).has(portablePathKey(name))) {
      setRename({ ...rename, error: `“${name}” is already in use. Choose another filename.` })
      return
    }
    draftEdited()
    setEntries(entries.map((entry) => entry.path === path ? { ...entry, path: name } : entry))
    closeRename(name)
  }

  function pickFiles(files: FileList | null) {
    if (!files || draftLocked || readingFiles.current || activeOperation.current) return
    try {
      addEntries(filesToEntries(files, limits.maxEntries))
    } catch (error) {
      if (error instanceof Error) setError(error.message)
    }
  }

  function openPicker(kind: 'file' | 'folder') {
    const input = kind === 'file' ? fileInput.current : folderInput.current
    if (!input) return
    onDismissReceipt()
    input.value = ''
    input.click()
  }

  function finish(share: OwnedShare) {
    setEntries([])
    setRename(null)
    setClipboardNotice('')
    setPaste('')
    setLanguage('text')
    setMode('files')
    setFileTitle('')
    setPasteTitle('')
    setExpiry('never')
    draftEdited()
    pasteRetryKey.current = null
    setCopied(false)
    setExpanded(false)
    onCreate(share)
  }

  function showInterruption(message: string, action: Interruption['action'], neutral = false) {
    if (action === 'edit') retryKey.current = null
    setInterruption({ message, action, neutral })
  }

  function retryUncertain(message: string, neutral: boolean) {
    // A missing or older failed row can be observed before a request claims
    // the key. Sending the same draft with that key is safe either way.
    setInterruption({ message, action: 'retry', neutral, keepDraft: true })
  }

  async function checkOutcome(key: string, signal: AbortSignal) {
    setTransfer(null)
    setChecking(true)
    try {
      return await reconcileUpload(ownerId, key, signal)
    } catch {
      return null
    } finally {
      if (!signal.aborted) setChecking(false)
    }
  }

  async function upload(action: 'start' | 'retry' | 'check' | 'discard') {
    if (activeOperation.current || readingFiles.current) return
    const operation = new AbortController()
    activeOperation.current = operation
    const key = retryKey.current ?? newRetryKey(serverNow())
    retryKey.current = key
    setInterruption(null)
    setError('')

    function handleStatus(status: Awaited<ReturnType<typeof checkOutcome>>) {
      if (operation.signal.aborted) return true
      switch (status?.state) {
        case 'committed':
          finish(status.share)
          return true
        case 'receiving':
          showInterruption('The server is still processing your files.', 'check', true)
          return true
        case 'revoked':
          showInterruption('This upload is no longer active. Edit the draft to create a new link.', 'edit')
          return true
        case 'expired':
          showInterruption('This upload has expired. Check your clock and edit the draft to start again.', 'edit')
          return true
        default:
          return false
      }
    }

    try {
      if (action === 'discard') {
        setChecking(true)
        try {
          const status = await discardUploadStatus(ownerId, key, operation.signal)
          if (operation.signal.aborted) return
          if (status.state === 'revoked' || status.state === 'expired') {
            focusDraft.current = true
            draftEdited()
          } else if (!handleStatus(status)) {
            showInterruption('Could not release the draft. Check the upload status.', 'check')
          }
        } catch {
          if (!operation.signal.aborted) {
            showInterruption('Could not release the draft. Try again when you’re connected.', 'check')
          }
        }
        return
      }
      if (action !== 'start') {
        const status = await checkOutcome(key, operation.signal)
        if (handleStatus(status)) return
        if (!status) {
          showInterruption('Could not check the upload status. Try again when you’re connected.', 'check')
          return
        }
        if (action === 'check') {
          retryUncertain('No link is confirmed yet. Retry this upload.', true)
          return
        }
      }
      setTransfer({ phase: 'uploading', loaded: 0, total: selectedBytes, percent: 0, bytesPerSecond: null })
      const upload = sendFiles(ownerId, key, fileTitle, expiry, entries, setTransfer)
      cancelUpload.current = upload.cancel
      if (action === 'retry') requestAnimationFrame(() => cancelButton.current?.focus())
      try {
        const share = await upload.outcome
        if (!operation.signal.aborted) finish(share)
      } catch (error) {
        if (operation.signal.aborted) return
        if (error instanceof ApiError && error.retryable) {
          const status = await checkOutcome(key, operation.signal)
          if (handleStatus(status)) return
          if (!status) {
            showInterruption('Could not confirm the upload outcome. Check the status before retrying.', 'check')
            return
          }
          const canceled = error.code === 'upload_canceled'
          if (status.state === 'missing' || action === 'retry') {
            retryUncertain(error.message, canceled)
          } else {
            showInterruption(error.message, 'retry', canceled)
          }
        } else {
          showInterruption(error instanceof Error ? error.message : 'Upload failed. Check your files and try again.', 'edit')
        }
      }
    } finally {
      cancelUpload.current = null
      activeOperation.current = null
      if (!operation.signal.aborted) {
        setTransfer(null)
        setChecking(false)
      }
    }
  }

  async function submit(event: FormEvent) {
    event.preventDefault()
    if (busy || reading || validation || (mode === 'files' && rename)) return
    setError('')
    if (mode === 'files') {
      if (!entries.length) {
        setError('Add a file or folder to create a share.')
      } else if (!interruption || interruption.action === 'edit') {
        void upload('start')
      }
      return
    }
    if (!paste.trim()) {
      setError('Enter some text or code to create a share.')
      document.getElementById('paste-text')?.focus()
      return
    }
    if (activeOperation.current) return
    const operation = new AbortController()
    activeOperation.current = operation
    const key = pasteRetryKey.current ?? newRetryKey(serverNow())
    pasteRetryKey.current = key
    setSavingPaste(true)
    try {
      const share = await createPaste(ownerId, key, pasteTitle, paste, language, expiry, operation.signal)
      if (!operation.signal.aborted) finish(share)
    } catch (error) {
      if (!operation.signal.aborted) {
        if (error instanceof ApiError && ['paste_retry_expired', 'paste_retry_revoked'].includes(error.code)) {
          pasteRetryKey.current = null
        }
        setError(error instanceof Error ? error.message : 'Could not save your paste. Try again.')
      }
    } finally {
      activeOperation.current = null
      if (!operation.signal.aborted) setSavingPaste(false)
    }
  }

  function newShare() {
    onDismissReceipt()
    requestAnimationFrame(() => filesTab.current?.focus())
  }

  if (created) {
    return (
      <section className="surface composer" aria-labelledby="share-ready">
        <div className="receipt-main">
          <div className="receipt-icon"><Check size={26} /></div>
          <div className="receipt-heading">
            <h2 id="share-ready" tabIndex={-1} ref={receiptHeading}>Your link is ready</h2>
            <p>{created.title}</p>
          </div>
          <div className="receipt-url">
            <Input aria-label="Share link" value={created.url} readOnly onFocus={(event) => event.target.select()} />
            <Button onClick={async () => setCopied(await copyLink(created))}>
              {copied ? <Check /> : <Copy />} {copied ? 'Copied' : 'Copy link'}
            </Button>
          </div>
        </div>
        <div className="composer-foot">
          <Button variant="outline" type="button" onClick={newShare}><Plus /> New share</Button>
          <Button variant="ghost" asChild><a href={created.url} target="_blank" rel="noreferrer">Open share <ExternalLink /></a></Button>
        </div>
      </section>
    )
  }

  return (
    <form ref={form} className="surface composer" aria-label="Create a share" onSubmit={submit}>
      <Tabs value={mode} onValueChange={(value) => { onDismissReceipt(); setError(''); setRename(null); setMode(value) }}>
        <div className="composer-bar">
          <TabsList
            aria-label="Share type"
            variant="line"
            className="composer-tabs"
            data-pointer-focus={tabPointerFocus ? '' : undefined}
            onPointerDownCapture={() => setTabPointerFocus(true)}
            onKeyDownCapture={() => setTabPointerFocus(false)}
            onBlur={(event) => {
              if (!event.currentTarget.contains(event.relatedTarget)) setTabPointerFocus(false)
            }}
          >
            <TabsTrigger ref={filesTab} value="files" disabled={draftLocked || reading}><File /> Upload files</TabsTrigger>
            <TabsTrigger value="paste" disabled={draftLocked || reading}><Code2 /> Paste text</TabsTrigger>
          </TabsList>
        </div>
        <TabsContent value="files" className="composer-content">
          <input ref={fileInput} type="file" multiple hidden aria-label="Select files" onChange={(event) => pickFiles(event.target.files)} />
          <input ref={setFolderInput} type="file" multiple hidden aria-label="Select a folder" onChange={(event) => pickFiles(event.target.files)} />
          <div
            className="drop-area"
            data-dragging={dragging}
            data-compact={entries.length > 0}
            onDragEnter={(event) => {
              event.preventDefault()
              if (!event.dataTransfer.types.includes('Files') || draftLocked || reading) return
              dragDepth.current++
              setDragging(true)
            }}
            onDragOver={(event) => {
              event.preventDefault()
              event.dataTransfer.dropEffect = draftLocked || reading ? 'none' : 'copy'
            }}
            onDragLeave={(event) => {
              event.preventDefault()
              dragDepth.current = Math.max(0, dragDepth.current - 1)
              if (!dragDepth.current) setDragging(false)
            }}
            onDrop={handleDrop}
          >
            {!entries.length && <div className="upload-illustration" aria-hidden="true"><div><ArrowUpFromLine size={25} strokeWidth={1.8} /></div></div>}
            <div className="drop-text">
              <p>{reading ? 'Reading dropped items…' : dragging ? 'Drop to add to your share' : entries.length ? 'Add more files or folders' : 'Drag and drop files or a folder'}</p>
              {!entries.length && <span>You can also paste an image from your clipboard.</span>}
            </div>
            <div className="drop-actions">
              <Button variant="outline" type="button" disabled={draftLocked || reading} onClick={() => openPicker('file')}>
                <Plus /> Choose files
              </Button>
              <Button variant="ghost" type="button" disabled={draftLocked || reading} onClick={() => openPicker('folder')}>
                <Folder /> Choose folder
              </Button>
            </div>
          </div>
          <p className="sr-only" role="status">{clipboardNotice}</p>
          {entries.length > 0 && (
            <section className="staged-files" aria-label="Selected items">
              <div className="staged-header">
                <span>{selectionLabel} <span className="middot">·</span> {formatSize(selectedBytes)}</span>
                <Button type="button" variant="ghost" size="sm" onClick={() => { setEntries([]); setRename(null); setClipboardNotice(''); setExpanded(false); draftEdited() }} disabled={draftLocked || reading}>Clear all</Button>
              </div>
              <ul>
                {visibleItems.map(({ path, blob, pasted }) => (
                  <li key={path}>
                    {blob ? <File size={16} aria-hidden="true" /> : <Folder size={16} aria-hidden="true" />}
                    {rename?.path === path ? (
                      <>
                        <Input className="staged-name staged-name-input" aria-label="Filename" aria-invalid={Boolean(rename.error)} autoFocus
                          value={rename.name} onFocus={(event) => event.target.select()} onChange={(event) => setRename({ path, name: event.target.value })}
                          onKeyDown={(event) => {
                            if (event.key === 'Enter' && !event.nativeEvent.isComposing) { event.preventDefault(); saveName() }
                            if (event.key === 'Escape') { event.preventDefault(); closeRename(path) }
                          }} />
                        <Button type="button" size="icon-sm" variant="ghost" aria-label="Save filename" title="Save filename" onClick={saveName} disabled={draftLocked || reading}><Check /></Button>
                        <Button type="button" size="icon-sm" variant="ghost" aria-label="Cancel rename" title="Cancel rename" onClick={() => closeRename(path)}><X /></Button>
                      </>
                    ) : (
                      <>
                        <span className="staged-name" title={path}>{path}</span>
                        <span className="staged-size">{blob ? formatSize(blob.size) : 'Folder'}</span>
                        {pasted && <Button type="button" size="icon-sm" variant="ghost" aria-label={`Rename ${path}`} title="Rename file"
                          ref={(button) => {
                            if (button && focusRename.current === path) {
                              focusRename.current = null
                              button.focus()
                            }
                          }}
                          onClick={() => setRename({ path, name: path })} disabled={draftLocked || reading}><Pencil /></Button>}
                        <Button type="button" size="icon-sm" variant="ghost" aria-label={`Remove ${path}`} onClick={() => removeEntry(path)} disabled={draftLocked || reading}><X /></Button>
                      </>
                    )}
                  </li>
                ))}
              </ul>
              {staged.length > 3 && (
                <Button type="button" variant="ghost" size="sm" className="w-full" aria-expanded={expanded} onClick={() => { setExpanded(!expanded); setRename(null) }}>
                  {expanded ? <ChevronUp /> : <ChevronDown />}
                  {expanded ? 'Show fewer items' : `Show all ${staged.length} items`}
                </Button>
              )}
            </section>
          )}
          <p className="sr-only" role="status">{transfer || checking ? transferLabel(transfer?.phase, checking) : ''}</p>
          {(transfer || checking || interruption) && (
            <div className="upload-progress" data-error={Boolean(interruption && !interruption.neutral)}>
              <div className="transfer-heading">
                <div>
                  <strong role={interruption ? 'alert' : undefined}>{interruption?.message ?? transferLabel(transfer?.phase, checking)}</strong>
                  {interruption ? (
                    <span>Your files are still selected.</span>
                  ) : transfer?.phase === 'uploading' ? (
                    <span>
                      {formatSize(transfer.loaded)} of {formatSize(transfer.total)} · {transfer.percent}%
                      {transfer.bytesPerSecond !== null && ` · ${formatSize(Math.round(transfer.bytesPerSecond))}/s`}
                    </span>
                  ) : transfer?.phase === 'saving' ? <span>{formatSize(transfer.loaded)} sent</span> : null}
                </div>
                {transfer?.phase === 'uploading' && (
                  <Button ref={cancelButton} type="button" size="sm" variant="outline" onClick={() => cancelUpload.current?.()}>Cancel</Button>
                )}
                {interruption && interruption.action !== 'edit' && (
                  <div className="transfer-actions">
                    {draftLocked && (
                      <Button type="button" size="sm" variant="outline" onClick={() => void upload('discard')}>Edit draft</Button>
                    )}
                    <Button ref={retryButton} type="button" size="sm" disabled={reading} onClick={() => void upload(interruption.action === 'check' ? 'check' : 'retry')}>
                      {interruption.action === 'check' ? 'Check status' : 'Retry'}
                    </Button>
                  </div>
                )}
              </div>
              {transfer && <Progress value={transfer.percent} aria-label="File upload progress" />}
            </div>
          )}
        </TabsContent>
        <TabsContent value="paste" className="composer-content paste-form">
          <div className="paste-bar">
            <label htmlFor="paste-text">Text or code</label>
            <Select value={language} onValueChange={(value) => { pasteEdited(); setLanguage(value as Language) }} disabled={busy}>
              <SelectTrigger aria-label="Language" size="sm"><SelectValue /></SelectTrigger>
              <SelectContent>
                {Object.entries(languages).map(([id, label]) => <SelectItem key={id} value={id}>{label}</SelectItem>)}
              </SelectContent>
            </Select>
          </div>
          <Textarea id="paste-text" value={paste} onChange={(event) => { pasteEdited(); setPaste(event.target.value) }} placeholder="Paste your text or code here…" spellCheck={false} autoCapitalize="off" autoCorrect="off" disabled={busy} />
          <div className="paste-count">{pasteCount} {pasteCount === 1 ? 'line' : 'lines'}</div>
        </TabsContent>
      </Tabs>
      {(rename?.error || validation || error) && <p className="action-error" role="alert">{rename?.error || validation || error}</p>}
      <div className="composer-foot">
        <Input ref={titleInput} aria-label="Share name (optional)" placeholder="Share name (optional)" value={mode === 'files' ? fileTitle : pasteTitle} onChange={(event) => {
          if (mode === 'files') {
            draftEdited()
            setFileTitle(event.target.value)
          } else {
            pasteEdited()
            setPasteTitle(event.target.value)
          }
        }} disabled={draftLocked || reading} className="share-title-input" />
        <Select value={expiry} onValueChange={(value) => {
          draftEdited()
          pasteRetryKey.current = null
          setExpiry(value as Expiry)
        }} disabled={draftLocked || reading}>
          <SelectTrigger aria-label="Link expires" title="Link expires" className="expiry-select">
            <Clock aria-hidden="true" />
            <SelectValue />
          </SelectTrigger>
          <SelectContent>
            {Object.entries(expiries).map(([id, label]) => (
              <SelectItem key={id} value={id}>{id === 'never' ? 'Never expires' : `Expires in ${label}`}</SelectItem>
            ))}
          </SelectContent>
        </Select>
        <Button type="submit" disabled={busy || reading || Boolean(validation) || (mode === 'files' && (Boolean(rename) || (Boolean(interruption) && interruption?.action !== 'edit')))} className="create-button">
          {busy ? <UploadCloud /> : <Link2 />} {busy ? 'Creating link…' : 'Create link'}
        </Button>
      </div>
    </form>
  )
}
