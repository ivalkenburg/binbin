import { useMemo, useState, type CSSProperties } from 'react'
import { ArrowDownToLine, ChevronRight, Code2, Copy, Download, File, FileText, Folder, FolderOpen, Link2Off } from 'lucide-react'
import { Button } from '@/components/ui/button'
import { LoadingIndicator } from '@/components/ui/loading-indicator'
import { fileLabel, formatSize, indexPaste, languages, pasteFilename, pastePage, downloadBlob, type ShareEntry, type FileShare, type PasteShare, type PublicShare } from '@/lib/shares'
import { fileHref, rawHref, zipHref } from '@/lib/api'

type FileNode = { path: string; name: string; file: ShareEntry }
type FolderNode = { path: string; name: string; children: Map<string, FileNode | FolderNode> }
type TreeNode = FileNode | FolderNode
const filenameOrder = new Intl.Collator(undefined, { numeric: true })

function buildTree(entries: ShareEntry[]) {
  const root: FolderNode = { path: '', name: '', children: new Map() }
  for (const entry of entries) {
    const parts = entry.path.split('/')
    let parent = root
    let path = ''
    for (const [index, name] of parts.entries()) {
      path = path ? path + '/' + name : name
      const existing = parent.children.get(name)
      const file = index === parts.length - 1 && entry.kind === 'file' ? entry : undefined
      if (file) {
        parent.children.set(name, { path, name, file })
      } else {
        const folder = existing && 'children' in existing
          ? existing : { path, name, children: new Map<string, TreeNode>() }
        parent.children.set(name, folder)
        parent = folder
      }
    }
  }
  return root
}

type TreeProps = {
  folder: FolderNode
  token: string
  depth: number
  expansion: Map<string, boolean>
}

function FileTree({ folder, depth, expansion, token }: TreeProps) {
  const sorted = useMemo(() => Array.from(folder.children.values()).sort((a, b) => {
    const aFile = 'file' in a
    const bFile = 'file' in b
    return Number(aFile) - Number(bFile) || filenameOrder.compare(a.name, b.name)
  }), [folder.children])
  const spacing = { '--tree-depth': Math.min(depth, 9) } as CSSProperties
  return (
    <ul className="file-tree">
      {sorted.map((node) => {
        if ('children' in node) {
          return <FolderRow key={node.path} folder={node} depth={depth} expansion={expansion} token={token} />
        }
        return (
          <li key={node.path} className="tree-row file-row" style={spacing}>
            <a className="tree-file-name" href={fileHref(token, node.file.id)} target="_blank" rel="noreferrer" title={`Open ${node.path}`}>
              <File size={16} aria-hidden="true" />
              <span>{node.name}</span>
            </a>
            <span className="tree-size">{formatSize(node.file.size)}</span>
            <Button size="icon-sm" variant="ghost" asChild>
              <a href={fileHref(token, node.file.id, true)} download aria-label={`Download ${node.path}`} title={`Download ${node.name}`}><ArrowDownToLine /></a>
            </Button>
          </li>
        )
      })}
    </ul>
  )
}

function FolderRow({ folder, depth, expansion, token }: TreeProps) {
  const [expanded, setExpanded] = useState(() => expansion.get(folder.path) ?? depth === 0)
  const spacing = { '--tree-depth': Math.min(depth, 9) } as CSSProperties
  const Icon = expanded ? FolderOpen : Folder
  function toggle() {
    expansion.set(folder.path, !expanded)
    setExpanded(!expanded)
  }
  return (
    <li>
      <button type="button" className="tree-row folder-row" style={spacing} aria-expanded={expanded} onClick={toggle}>
        <ChevronRight className="tree-chevron" size={15} aria-hidden="true" />
        <Icon className="folder-icon" size={17} aria-hidden="true" />
        <span title={folder.path}>{folder.name}</span>
      </button>
      {expanded && (folder.children.size > 0
        ? <FileTree folder={folder} depth={depth + 1} expansion={expansion} token={token} />
        : <div className="tree-row tree-empty" style={spacing}>Empty folder</div>)}
    </li>
  )
}

export function Recipient({ share, loading, copy, token }: {
  share: PublicShare | undefined
  token: string
  loading: boolean
  copy: (text: string, success: string) => Promise<boolean>
}) {
  return (
    <main id="main-content" className="page-frame recipient-content">
      <div className="loading-region">
        {share && (
          <div className="recipient-share" inert={loading} aria-busy={loading}>
            {share.kind === 'files'
              ? <SharedFiles key={share.id} share={share} token={token} />
              : <SharedPaste key={share.id} share={share} copy={copy} token={token} />}
          </div>
        )}
        {loading && (
          <div className={share ? 'loading-overlay' : 'surface recipient-panel'}>
            <LoadingIndicator label="Opening share…" />
          </div>
        )}
        {!loading && !share && (
          <div className="recipient-empty">
            <span className="recipient-type"><Link2Off size={28} aria-hidden="true" /></span>
            <h1>Share unavailable</h1>
            <p>Check the link or ask the sender for a new one.</p>
            <Button asChild variant="outline"><a href="/">Go to workspace</a></Button>
          </div>
        )}
      </div>
    </main>
  )
}

function SharedFiles({ share, token }: { share: FileShare; token: string }) {
  const root = useMemo(() => buildTree(share.entries), [share.entries])
  // Keep nested expansion choices when an ancestor collapses and unmounts its children.
  const [expansion] = useState(() => new Map<string, boolean>())
  const Icon = share.hasFolders ? Folder : File
  return (
    <>
      <div className="recipient-heading">
        <span className="recipient-type"><Icon size={25} /></span>
        <div>
          <h1>{share.title}</h1>
          <p>{fileLabel(share.fileCount)} <span className="middot">·</span> {formatSize(share.totalBytes)}</p>
        </div>
        <Button className="recipient-primary" asChild>
          <a href={zipHref(token)} download><Download /> Download ZIP</a>
        </Button>
      </div>
      <section className="surface recipient-panel" aria-label="Shared files">
        <div className="recipient-panel-bar"><h2>Files</h2></div>
        <FileTree folder={root} depth={0} expansion={expansion} token={token} />
      </section>
      {share.hasFolders && <p className="download-note">The ZIP keeps the original folder structure.</p>}
    </>
  )
}

const LINES_PER_PAGE = 1000

function SharedPaste({ share, copy, token }: { share: PasteShare; copy: (text: string, success: string) => Promise<boolean>; token: string }) {
  const [page, setPage] = useState(0)
  const count = share.lineCount
  const start = page * LINES_PER_PAGE
  const index = useMemo(() => indexPaste(share.text, LINES_PER_PAGE), [share.text])
  const lines = useMemo(() => pastePage(share.text, index, page), [share.text, index, page])
  const end = start + lines.length
  const languageLabel = languages[share.language] ?? share.language
  return (
    <>
      <div className="recipient-heading">
        <span className="recipient-type paste-type"><Code2 size={26} /></span>
        <div>
          <h1>{share.title}</h1>
          <p>{languageLabel} <span className="middot">·</span> {count} {count === 1 ? 'line' : 'lines'}</p>
        </div>
        <Button className="recipient-primary" onClick={() => copy(share.text, 'Text copied')}><Copy /> Copy text</Button>
      </div>
      <section className="surface recipient-panel" aria-label="Shared text">
        <div className="recipient-panel-bar">
          <h2>{languageLabel}</h2>
          <div className="recipient-panel-actions">
            <Button size="sm" variant="ghost" asChild>
              <a href={rawHref(token)} target="_blank" rel="noreferrer" title="Open as plain text"><FileText /> Raw</a>
            </Button>
            <Button size="sm" variant="ghost" onClick={() => downloadBlob(new Blob([share.text], { type: 'text/plain;charset=utf-8' }), pasteFilename(share.title))}>
              <Download /> Download
            </Button>
          </div>
        </div>
        <pre key={page} className="code-view" tabIndex={0} aria-label="Paste contents"><code>
          {lines.map((line, index) => (
            <span className="code-line" key={start + index}><span aria-hidden="true" className="line-number">{start + index + 1}</span><span>{line}</span>{index < lines.length - 1 ? '\n' : ''}</span>
          ))}
        </code></pre>
        {count > LINES_PER_PAGE && (
          <nav className="paste-pages" aria-label="Paste pages">
            <span aria-live="polite">Lines {start + 1}–{end} of {count}</span>
            <Button size="sm" variant="outline" disabled={page === 0} onClick={() => setPage(page - 1)}>Previous</Button>
            <Button size="sm" variant="outline" disabled={end >= count} onClick={() => setPage(page + 1)}>Next</Button>
          </nav>
        )}
      </section>
    </>
  )
}
