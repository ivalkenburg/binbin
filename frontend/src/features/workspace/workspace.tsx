import { useEffect, useEffectEvent, useRef, useState, type FormEvent } from 'react'
import { Composer } from './composer'
import { ShareList } from './share-list'
import {
  AlertDialog, AlertDialogAction, AlertDialogCancel, AlertDialogContent, AlertDialogDescription,
  AlertDialogFooter, AlertDialogHeader, AlertDialogTitle,
} from '@/components/ui/alert-dialog'
import { Button } from '@/components/ui/button'
import {
  Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle,
} from '@/components/ui/dialog'
import { Input } from '@/components/ui/input'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import { ApiError, deleteShare, getOwnedShare, updateShare } from '@/lib/api'
import { expiries, scheduleExpiry, type Expiry, type Limits, type OwnedShare } from '@/lib/shares'

export function Workspace({ ownerId, limits, serverNow, copy, notify }: {
  ownerId: string
  limits: Limits
  serverNow: () => number
  copy: (text: string, success: string) => Promise<boolean>
  notify: (text: string) => void
}) {
  const [version, setVersion] = useState(0)
  const [refreshToken, setRefreshToken] = useState(0)
  const [receipt, setReceipt] = useState<{ share: OwnedShare; expired: boolean } | null>(null)
  const [pendingEdit, setPendingEdit] = useState<OwnedShare | null>(null)
  const [editTitle, setEditTitle] = useState('')
  const [editExpiry, setEditExpiry] = useState<Expiry | 'keep'>('keep')
  const [editCurrentExpiry, setEditCurrentExpiry] = useState('')
  const [saving, setSaving] = useState(false)
  const [editError, setEditError] = useState('')
  const [pendingDelete, setPendingDelete] = useState<OwnedShare | null>(null)
  const [deleting, setDeleting] = useState(false)
  const [deleteError, setDeleteError] = useState('')
  const titleInput = useRef<HTMLInputElement>(null)
  const shareChannel = useRef<BroadcastChannel>(null)
  const created = receipt && !receipt.expired ? receipt.share : null
  const refresh = () => setVersion((previous) => previous + 1)
  const copyLink = (share: OwnedShare) => copy(share.url, 'Share link copied')
  const refreshReceipt = useEffectEvent(async (signal: AbortSignal) => {
    if (!receipt) return
    const { id } = receipt.share
    try {
      const share = await getOwnedShare(ownerId, id, signal)
      if (!signal.aborted) setReceipt((current) => current?.share.id === id ? {
        share,
        expired: current.expired && share.expiresAt === current.share.expiresAt,
      } : current)
    } catch (error) {
      if (!signal.aborted && error instanceof ApiError && error.code === 'share_not_found') {
        setReceipt((current) => current?.share.id === id ? null : current)
      }
    }
  })

  useEffect(() => {
    const refreshVisible = () => {
      if (document.visibilityState === 'visible') setRefreshToken((previous) => previous + 1)
    }
    document.addEventListener('visibilitychange', refreshVisible)
    return () => document.removeEventListener('visibilitychange', refreshVisible)
  }, [])

  useEffect(() => {
    if (!('BroadcastChannel' in window)) return
    const channel = new BroadcastChannel(`binbin-shares-${ownerId}`)
    shareChannel.current = channel
    channel.addEventListener('message', () => {
      setRefreshToken((previous) => previous + 1)
    })
    return () => {
      channel.close()
      shareChannel.current = null
    }
  }, [ownerId])

  useEffect(() => {
    const controller = new AbortController()
    void refreshReceipt(controller.signal)
    return () => controller.abort()
  }, [refreshToken])

  useEffect(() => {
    if (created?.expiresAt == null) return
    return scheduleExpiry(created.expiresAt - serverNow(), () => {
      setReceipt((current) => current?.share === created ? { share: created, expired: true } : current)
    })
  }, [created, serverNow])

  async function confirmEdit(event: FormEvent) {
    event.preventDefault()
    const nextTitle = editTitle.trim()
    if (!pendingEdit || saving || !nextTitle) return
    const changes = {
      title: nextTitle === pendingEdit.title ? undefined : nextTitle,
      expiresIn: editExpiry === 'keep' ? undefined : editExpiry,
    }
    if (!changes.title && !changes.expiresIn) {
      setPendingEdit(null)
      return
    }
    setSaving(true)
    setEditError('')
    try {
      await updateShare(ownerId, pendingEdit.id, changes)
      shareChannel.current?.postMessage(null)
      setRefreshToken((previous) => previous + 1)
      setPendingEdit(null)
      notify('Share updated')
    } catch (error) {
      setEditError(error instanceof Error ? error.message : 'The share could not be updated. Try again.')
    } finally {
      setSaving(false)
    }
  }

  async function confirmDelete() {
    if (!pendingDelete || deleting) return
    setDeleting(true)
    setDeleteError('')
    try {
      await deleteShare(ownerId, pendingDelete.id)
      setReceipt((current) => current?.share.id === pendingDelete.id ? null : current)
      shareChannel.current?.postMessage(null)
      refresh()
      setPendingDelete(null)
      notify('Share deleted')
    } catch (error) {
      setDeleteError(error instanceof Error ? error.message : 'The share could not be deleted. Try again.')
    } finally {
      setDeleting(false)
    }
  }

  return (
    <main id="main-content" className="page-frame content">
      <div className="page-heading">
        <h1>New share</h1>
        <p>Upload files or paste text to create a shareable link.</p>
      </div>
      <Composer
        ownerId={ownerId}
        limits={limits}
        serverNow={serverNow}
        created={created}
        onCreate={(share) => { setReceipt({ share, expired: false }); shareChannel.current?.postMessage(null); refresh() }}
        onDismissReceipt={() => setReceipt(null)}
        copyLink={copyLink}
      />
      <ShareList
        ownerId={ownerId}
        version={version}
        refreshToken={refreshToken}
        onCopy={copyLink}
        onEdit={(share, currentExpiry) => {
          setEditError('')
          setEditTitle(share.title)
          setEditExpiry('keep')
          setEditCurrentExpiry(currentExpiry)
          setPendingEdit(share)
        }}
        onDelete={(share) => { setDeleteError(''); setPendingDelete(share) }}
      />
      <Dialog open={Boolean(pendingEdit)} onOpenChange={(open) => { if (!open && !saving) setPendingEdit(null) }}>
        <DialogContent
          className="edit-dialog"
          onOpenAutoFocus={(event) => {
            event.preventDefault()
            titleInput.current?.focus()
            titleInput.current?.select()
          }}
          onCloseAutoFocus={(event) => {
            event.preventDefault()
            document.getElementById('active-shares')?.focus()
          }}
        >
          <form className="edit-form" onSubmit={confirmEdit} aria-busy={saving}>
            <DialogHeader>
              <DialogTitle>Edit share</DialogTitle>
              <DialogDescription>
                Changes keep the same share link.
              </DialogDescription>
            </DialogHeader>
            <div className="edit-fields">
              <label htmlFor="edit-share-name">Name</label>
              <Input
                id="edit-share-name"
                ref={titleInput}
                value={editTitle}
                onChange={(event) => { setEditError(''); setEditTitle(event.target.value) }}
                readOnly={saving}
              />
              <label id="edit-share-expiry">Expires</label>
              <Select value={editExpiry} onValueChange={(value) => { setEditError(''); setEditExpiry(value as Expiry | 'keep') }} disabled={saving}>
                <SelectTrigger aria-labelledby="edit-share-expiry" className="w-full"><SelectValue /></SelectTrigger>
                <SelectContent>
                  <SelectItem value="keep">Keep current · {editCurrentExpiry}</SelectItem>
                  {Object.entries(expiries).map(([id, label]) => (
                    <SelectItem key={id} value={id}>{id === 'never' ? 'Never' : `In ${label} from now`}</SelectItem>
                  ))}
                </SelectContent>
              </Select>
            </div>
            {editError && <p className="action-error" role="alert">{editError}</p>}
            <DialogFooter>
              <Button type="button" variant="outline" disabled={saving} onClick={() => setPendingEdit(null)}>Cancel</Button>
              <Button type="submit" disabled={saving || !editTitle.trim()}>
                {saving ? 'Saving…' : 'Save'}
              </Button>
            </DialogFooter>
          </form>
        </DialogContent>
      </Dialog>
      <AlertDialog open={Boolean(pendingDelete)} onOpenChange={(open) => { if (!open && !deleting) setPendingDelete(null) }}>
        <AlertDialogContent className="delete-dialog" onCloseAutoFocus={(event) => {
          event.preventDefault()
          document.getElementById('active-shares')?.focus()
        }}>
          <AlertDialogHeader>
            <AlertDialogTitle>Delete this share?</AlertDialogTitle>
            <AlertDialogDescription>
              The link for <strong>{pendingDelete?.title}</strong> will stop working. This can’t be undone.
            </AlertDialogDescription>
          </AlertDialogHeader>
          {deleteError && <p className="action-error" role="alert">{deleteError}</p>}
          <AlertDialogFooter>
            <AlertDialogCancel disabled={deleting}>Cancel</AlertDialogCancel>
            <AlertDialogAction variant="destructive" disabled={deleting} onClick={(event) => { event.preventDefault(); void confirmDelete() }}>
              {deleting ? 'Deleting…' : 'Delete share'}
            </AlertDialogAction>
          </AlertDialogFooter>
        </AlertDialogContent>
      </AlertDialog>
    </main>
  )
}
