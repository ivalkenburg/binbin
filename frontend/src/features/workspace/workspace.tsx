import { useEffect, useRef, useState, type FormEvent } from 'react'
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
import { deleteShare, renameShare } from '@/lib/api'
import type { Limits, OwnedShare } from '@/lib/shares'

export function Workspace({ ownerId, limits, copy, notify }: {
  ownerId: string
  limits: Limits
  copy: (text: string, success: string) => Promise<boolean>
  notify: (text: string) => void
}) {
  const [version, setVersion] = useState(0)
  const [refreshToken, setRefreshToken] = useState(0)
  const [created, setCreated] = useState<OwnedShare | null>(null)
  const [pendingRename, setPendingRename] = useState<OwnedShare | null>(null)
  const [renameTitle, setRenameTitle] = useState('')
  const [renaming, setRenaming] = useState(false)
  const [renameError, setRenameError] = useState('')
  const [pendingDelete, setPendingDelete] = useState<OwnedShare | null>(null)
  const [deleting, setDeleting] = useState(false)
  const [deleteError, setDeleteError] = useState('')
  const renameInput = useRef<HTMLInputElement>(null)
  const refresh = () => setVersion((previous) => previous + 1)
  const copyLink = (share: OwnedShare) => copy(share.url, 'Share link copied')

  useEffect(() => {
    const refreshVisible = () => {
      if (document.visibilityState === 'visible') setRefreshToken((previous) => previous + 1)
    }
    document.addEventListener('visibilitychange', refreshVisible)
    return () => document.removeEventListener('visibilitychange', refreshVisible)
  }, [])

  async function confirmRename(event: FormEvent) {
    event.preventDefault()
    const nextTitle = renameTitle.trim()
    if (!pendingRename || renaming || !nextTitle) return
    setRenaming(true)
    setRenameError('')
    try {
      const updated = await renameShare(ownerId, pendingRename.id, nextTitle)
      setCreated((current) => current?.id === updated.id ? updated : current)
      setRefreshToken((previous) => previous + 1)
      setPendingRename(null)
      notify('Share renamed')
    } catch (error) {
      setRenameError(error instanceof Error ? error.message : 'The share could not be renamed. Try again.')
    } finally {
      setRenaming(false)
    }
  }

  async function confirmDelete() {
    if (!pendingDelete || deleting) return
    setDeleting(true)
    setDeleteError('')
    try {
      await deleteShare(ownerId, pendingDelete.id)
      setCreated((current) => current?.id === pendingDelete.id ? null : current)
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
        created={created}
        onCreate={(share) => { setCreated(share); refresh() }}
        onNewShare={() => setCreated(null)}
        copyLink={copyLink}
      />
      <ShareList
        ownerId={ownerId}
        version={version}
        refreshToken={refreshToken}
        onCopy={copyLink}
        onRename={(share) => { setRenameError(''); setRenameTitle(share.title); setPendingRename(share) }}
        onDelete={(share) => { setDeleteError(''); setPendingDelete(share) }}
      />
      <Dialog open={Boolean(pendingRename)} onOpenChange={(open) => { if (!open && !renaming) setPendingRename(null) }}>
        <DialogContent
          className="rename-dialog"
          onOpenAutoFocus={(event) => {
            event.preventDefault()
            renameInput.current?.focus()
            renameInput.current?.select()
          }}
          onCloseAutoFocus={(event) => {
            event.preventDefault()
            document.getElementById('active-shares')?.focus()
          }}
        >
          <form className="rename-form" onSubmit={confirmRename} aria-busy={renaming}>
            <DialogHeader>
              <DialogTitle>Rename share</DialogTitle>
              <DialogDescription>
                Renaming keeps the same share link.
              </DialogDescription>
            </DialogHeader>
            <Input
              ref={renameInput}
              aria-label="Share name"
              value={renameTitle}
              onChange={(event) => { setRenameError(''); setRenameTitle(event.target.value) }}
              readOnly={renaming}
            />
            {renameError && <p className="action-error" role="alert">{renameError}</p>}
            <DialogFooter>
              <Button type="button" variant="outline" disabled={renaming} onClick={() => setPendingRename(null)}>Cancel</Button>
              <Button type="submit" disabled={renaming || !renameTitle.trim()}>
                {renaming ? 'Saving…' : 'Save'}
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
