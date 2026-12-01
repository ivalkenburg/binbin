import { ArrowLeft, LogOut, Moon, Sun } from 'lucide-react'
import { Button } from '@/components/ui/button'

export type Theme = 'light' | 'dark'

export function Topbar({ theme, onTheme, recipient, username, onLogout, signingOut }: {
  theme: Theme
  onTheme: (theme: Theme) => void
  recipient: boolean
  username?: string
  onLogout: () => void
  signingOut: boolean
}) {
  const alternate = theme === 'dark' ? 'light' : 'dark'
  const ThemeIcon = theme === 'dark' ? Sun : Moon

  return (
    <header className="topbar">
      <div className="page-frame topbar-inner">
        <a className="brand" href="/" aria-label="Binbin workspace">
          <span className="brand-mark" data-logo="trays" aria-hidden="true"><span /><span /></span>
          <span>binbin<span className="brand-period">.</span></span>
        </a>
        <div className="topbar-actions">
          {recipient && (
            <Button variant="ghost" asChild>
              <a className="workspace-link" href="/" aria-label="Workspace"><ArrowLeft /> <span>Workspace</span></a>
            </Button>
          )}
          <Button variant="ghost" size="icon" aria-label={`Switch to ${alternate} mode`} title={`Switch to ${alternate} mode`} onClick={() => onTheme(alternate)}>
            <ThemeIcon size={18} />
          </Button>
          {username && (
            <div className="account">
              <strong title={username}>{username}</strong>
              <Button variant="ghost" size="icon" aria-label="Sign out" title="Sign out" disabled={signingOut} onClick={onLogout}><LogOut /></Button>
            </div>
          )}
        </div>
      </div>
    </header>
  )
}
