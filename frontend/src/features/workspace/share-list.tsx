import { useEffect, useState } from 'react'
import { Archive, ArrowDownUp, Clock, Code2, Copy, Ellipsis, ExternalLink, File, Files, Folder, Pencil, Search, Trash2 } from 'lucide-react'
import { Button } from '@/components/ui/button'
import { LoadingIndicator } from '@/components/ui/loading-indicator'
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuSeparator, DropdownMenuTrigger } from '@/components/ui/dropdown-menu'
import { Input } from '@/components/ui/input'
import { Select, SelectContent, SelectItem, SelectTrigger, SelectValue } from '@/components/ui/select'
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from '@/components/ui/table'
import { expiresIn, expiresSoon, fileLabel, formatSize, openLabel, relativeDate, scheduleExpiry, type OwnedShare } from '@/lib/shares'
import { listShares, type SharePage, type ShareSort } from '@/lib/api'

const sortLabels: Record<ShareSort, string> = {
  newest: 'Newest first',
  oldest: 'Oldest first',
  'name-asc': 'Name A–Z',
  'name-desc': 'Name Z–A',
  'expiring-soon': 'Expiring soonest',
  'last-opened': 'Last opened',
  'most-opened': 'Most opened',
}

type ShareListProps = {
  ownerId: string
  version: number
  refreshToken: number
  onCopy: (share: OwnedShare) => Promise<boolean>
  onEdit: (share: OwnedShare, currentExpiry: string) => void
  onDelete: (share: OwnedShare) => void
}

export function ShareList({ ownerId, version, refreshToken, onCopy, onEdit, onDelete }: ShareListProps) {
  const [query, setQuery] = useState('')
  const [filter, setFilter] = useState('all')
  const [sort, setSort] = useState<ShareSort>('newest')
  const [settled, setSettled] = useState<{
    queryKey: string; fetchKey: string; snapshot?: { page: SharePage; receivedAt: number }; error?: string
  }>()
  const [cursors, setCursors] = useState<{ version: number; items: string[] }>({ version, items: [] })
  const [reload, setReload] = useState(0)
  const [tick, setTick] = useState(0)
  const search = query.trim()
  const stack = cursors.version === version ? cursors.items : []
  const cursor = stack.at(-1) ?? null
  const queryKey = JSON.stringify([search, filter, sort, cursor])
  const fetchKey = JSON.stringify([queryKey, version, reload, refreshToken])
  const result = settled?.queryKey === queryKey ? settled : undefined
  const { snapshot, error } = result ?? {}
  const page = snapshot?.page
  const loading = settled?.fetchKey !== fetchKey
  const displayed = snapshot ?? (loading ? settled?.snapshot : undefined)
  const now = displayed ? displayed.page.serverTime + tick - displayed.receivedAt : 0
  const rows = displayed?.page.items
  const hasRows = Boolean(rows?.length)
  const loadingResults = loading && !result

  useEffect(() => {
    const controller = new AbortController()
    const delay = window.setTimeout(async () => {
      try {
        const page = await listShares(ownerId, search, filter, sort, cursor, controller.signal)
        if (controller.signal.aborted) return
        if (cursor && !page.items.length) {
          setCursors({ version, items: [] })
          return
        }
        const receivedAt = performance.now()
        setTick(receivedAt)
        setSettled({ queryKey, fetchKey, snapshot: { page, receivedAt } })
      } catch (error) {
        if (!controller.signal.aborted) {
          setSettled((previous) => ({
            queryKey,
            fetchKey,
            snapshot: previous?.queryKey === queryKey ? previous.snapshot : undefined,
            error: error instanceof Error ? error.message : 'Could not load shares.',
          }))
        }
      }
    }, search && !cursor ? 150 : 0)
    return () => { controller.abort(); window.clearTimeout(delay) }
  }, [ownerId, search, filter, sort, cursor, version, queryKey, fetchKey])

  useEffect(() => {
    if (snapshot?.page.nextExpiryInMs == null) return
    const remaining = snapshot.page.nextExpiryInMs - (performance.now() - snapshot.receivedAt)
    return scheduleExpiry(remaining, () => setReload((count) => count + 1))
  }, [snapshot])

  useEffect(() => {
    if (!hasRows) return
    const timer = window.setInterval(() => setTick(performance.now()), 60_000)
    return () => window.clearInterval(timer)
  }, [hasRows])

  function navigate(items: string[]) {
    setCursors({ version, items })
  }

  return (
    <section className="share-section" aria-labelledby="active-shares">
      <div className="section-heading">
        <h2 id="active-shares" tabIndex={-1}>Active shares {page && <span>{page.total}</span>}</h2>
        <div className="share-filters">
          <label className="search-field">
            <Search size={16} aria-hidden="true" />
            <Input aria-label="Search shares" type="search" placeholder="Search shares…" value={query} maxLength={120} onChange={(event) => { setQuery(event.target.value); navigate([]) }} />
          </label>
          <Select value={filter} onValueChange={(value) => { setFilter(value); navigate([]) }}>
            <SelectTrigger aria-label="Filter by share type"><SelectValue /></SelectTrigger>
            <SelectContent>
              <SelectItem value="all">All types</SelectItem>
              <SelectItem value="files">Files</SelectItem>
              <SelectItem value="paste">Pastes</SelectItem>
            </SelectContent>
          </Select>
          <Select value={sort} onValueChange={(value) => { setSort(value as ShareSort); navigate([]) }}>
            <SelectTrigger aria-label="Sort shares" className="share-sort"><ArrowDownUp /><SelectValue /></SelectTrigger>
            <SelectContent position="popper" align="end">
              {Object.entries(sortLabels).map(([value, label]) => <SelectItem key={value} value={value}>{label}</SelectItem>)}
            </SelectContent>
          </Select>
        </div>
      </div>
      <div className="loading-region">
        <div className="surface shares-table" aria-busy={loading}>
          {error ? (
            <div className="table-empty">
              <p role="alert">{error}</p>
              <Button type="button" variant="outline" disabled={loading} onClick={() => setReload((count) => count + 1)}>
                {loading ? 'Retrying…' : 'Try again'}
              </Button>
            </div>
          ) : hasRows ? (
            <Table aria-label="Active shares">
              <TableHeader>
                <TableRow>
                  <TableHead scope="col">Name</TableHead>
                  <TableHead scope="col" className="share-details-col">Details</TableHead>
                  <TableHead scope="col" className="share-activity-col">Activity</TableHead>
                  <TableHead scope="col" className="share-date-col">Created</TableHead>
                  <TableHead scope="col" className="share-actions-col"><span className="sr-only">Actions</span></TableHead>
                </TableRow>
              </TableHeader>
              <TableBody inert={loadingResults}>
                {rows?.map((share) => (
                  <ShareRow key={share.id} share={share} now={now} onCopy={onCopy} onEdit={onEdit} onDelete={onDelete} />
                ))}
              </TableBody>
            </Table>
          ) : (
            <div className="table-empty" inert={loadingResults}>
              {!loadingResults && (
                <>
                  <Archive size={27} aria-hidden="true" />
                  <strong>{search || filter !== 'all' ? 'No matching shares' : 'No active shares'}</strong>
                  <p>{search || filter !== 'all' ? 'Try another search or filter.' : 'Create a share and it will appear here.'}</p>
                </>
              )}
            </div>
          )}
        </div>
        {loadingResults && (
          <div className="loading-overlay">
            <LoadingIndicator label="Loading shares…" />
          </div>
        )}
      </div>
      {(cursor || page?.next || (loading && displayed?.page.next)) && (
        <nav className="share-pages" aria-label="Share pages">
          <Button type="button" variant="outline" disabled={!cursor || loading} onClick={() => navigate(stack.slice(0, -1))}>Previous</Button>
          <Button type="button" variant="outline" disabled={!page?.next || loading} onClick={() => page?.next && navigate([...stack, page.next])}>Next</Button>
        </nav>
      )}
    </section>
  )
}

function ShareRow({ share, now, onCopy, onEdit, onDelete }: {
  share: OwnedShare
  now: number
  onCopy: ShareListProps['onCopy']
  onEdit: ShareListProps['onEdit']
  onDelete: ShareListProps['onDelete']
}) {
  const paste = share.kind === 'paste'
  const folder = !paste && share.hasFolders
  const type = paste ? 'Paste' : folder ? 'Folder' : share.fileCount === 1 ? 'File' : 'Files'
  const Icon = paste ? Code2 : folder ? Folder : type === 'Files' ? Files : File
  const lines = share.lineCount
  const details = paste
    ? lines + (lines === 1 ? ' line' : ' lines')
    : `${fileLabel(share.fileCount)} · ${formatSize(share.totalBytes)}`
  const date = new Date(share.createdAt)
  const relative = relativeDate(share.createdAt, now)
  const opened = share.lastOpenedAt === null ? null : new Date(share.lastOpenedAt)
  const activity = share.openCount ? openLabel(share.openCount) : 'Not opened yet'
  const lastOpen = opened && lastOpened(opened.getTime(), now)
  const expires = share.expiresAt === null ? null : new Date(share.expiresAt)
  const left = expires && expiresIn(expires.getTime(), now)
  const soon = Boolean(expires && expiresSoon(expires.getTime(), now))
  // Wrap the phone summary between parts, never inside one.
  const mobileDetails = [details, relative, activity, lastOpen, left && `expires ${left}`]
    .filter(Boolean).map((part) => String(part).replaceAll(' ', '\u00a0')).join(' · ')
  return (
    <TableRow>
      <TableCell>
        <a className="share-name" href={share.url} aria-description={type}>
          <span className="type-icon" data-type={share.kind} title={type}><Icon size={16} aria-hidden="true" /></span>
          <span className="share-name-text">
            <span title={share.title}>{share.title}</span>
            <span className="mobile-share-details">{mobileDetails}</span>
          </span>
        </a>
      </TableCell>
      <TableCell className="share-details-col">{details}</TableCell>
      <TableCell className="share-activity-col">
        <span>{activity}</span>
        {opened && (
          <time className="share-subline" dateTime={opened.toISOString()} title={`Last opened ${opened.toLocaleString()}`}>
            {lastOpen}
          </time>
        )}
      </TableCell>
      <TableCell className="share-date-col">
        <time dateTime={date.toISOString()} title={date.toLocaleString()}>{relative}</time>
        {expires && left && (
          <span className="share-subline share-expiry" data-soon={soon} title={`Expires ${expires.toLocaleString()}`}>
            {soon && <Clock size={12} aria-hidden="true" />}expires {left}
          </span>
        )}
      </TableCell>
      <TableCell className="share-actions-col">
        <div className="row-actions">
          <Button variant="ghost" size="icon-sm" type="button" aria-label={`Copy link for ${share.title}`} title="Copy link" onClick={() => onCopy(share)}><Copy /></Button>
          <DropdownMenu>
            <DropdownMenuTrigger asChild>
              <Button variant="ghost" size="icon-sm" aria-label={`Actions for ${share.title}`} title="Share actions"><Ellipsis /></Button>
            </DropdownMenuTrigger>
            <DropdownMenuContent align="end">
              <DropdownMenuItem asChild><a href={share.url} target="_blank" rel="noreferrer"><ExternalLink /> Open share</a></DropdownMenuItem>
              <DropdownMenuItem onSelect={() => onCopy(share)}><Copy /> Copy link</DropdownMenuItem>
              <DropdownMenuItem onSelect={() => onEdit(share, expires ? left ?? 'expired' : 'never')}><Pencil /> Edit share</DropdownMenuItem>
              <DropdownMenuSeparator />
              <DropdownMenuItem variant="destructive" onSelect={() => onDelete(share)}><Trash2 /> Delete share</DropdownMenuItem>
            </DropdownMenuContent>
          </DropdownMenu>
        </div>
      </TableCell>
    </TableRow>
  )
}

function lastOpened(time: number, now: number) {
  const relative = relativeDate(time, now)
  return 'Last opened ' + (relative === 'Just now' ? 'just now' : relative)
}
