import { useCallback, useEffect, useRef, useState } from 'react'
import { CircleCheck, CircleX, X } from 'lucide-react'
import { Button } from '@/components/ui/button'
import { LoadingIndicator } from '@/components/ui/loading-indicator'
import { Recipient } from '@/features/recipient/recipient'
import { SignIn } from '@/features/sign-in/sign-in'
import { Workspace } from '@/features/workspace/workspace'
import { ApiError, SESSION_RECHECK, loadSession, logout, publicShare, type Session } from '@/lib/api'
import type { PublicShare } from '@/lib/shares'
import { Topbar, type Theme } from './topbar'

type Toast = { text: string; error?: boolean }
const recipientRoute = window.location.pathname.startsWith('/s/')
const token = /^\/s\/([a-zA-Z0-9_-]+)\/?$/.exec(window.location.pathname)?.[1]

function initialTheme(): Theme {
  try {
    return localStorage.getItem('binbin-theme') === 'dark' ? 'dark' : 'light'
  } catch {
    return 'light'
  }
}

function workspaceRoute(path: '/login' | '/') {
  if (window.location.pathname !== path) window.history.replaceState(null, '', path)
}

export function App() {
  const [theme, setTheme] = useState<Theme>(initialTheme)
  const [session, setSession] = useState<Session | null>()
  const [share, setShare] = useState<PublicShare>()
  const [loading, setLoading] = useState(true)
  const [loadError, setLoadError] = useState('')
  const [signInError, setSignInError] = useState('')
  const [reload, setReload] = useState(0)
  const [confirmingSignIn, setConfirmingSignIn] = useState(false)
  const [signingOut, setSigningOut] = useState(false)
  const [toast, setToast] = useState<Toast | null>(null)
  const sessionChannel = useRef<BroadcastChannel>(null)
  const currentLoad = useRef<AbortController>(null)
  const loaded = useRef(false)
  const authNeedsConfirmation = useRef<'sign-in' | 'sign-out' | null>(null)

  useEffect(() => {
    const root = document.documentElement
    root.classList.toggle('dark', theme === 'dark')
    root.style.colorScheme = theme
    const chromeColor = getComputedStyle(root).getPropertyValue('--bar').trim()
    document.querySelector('meta[name="theme-color"]')?.setAttribute('content', chromeColor)
    try { localStorage.setItem('binbin-theme', theme) } catch { /* Theme still applies for this page. */ }
  }, [theme])

  useEffect(() => {
    if (recipientRoute && loading) return
    document.title = recipientRoute ? (share?.title ?? 'Shared item') + ' · Binbin'
      : session === null ? 'Sign in · Binbin' : 'Binbin'
  }, [share, session, loading])

  const refresh = useCallback(() => {
    currentLoad.current?.abort()
    setReload((count) => count + 1)
  }, [])

  useEffect(() => {
    function onVisible() {
      if (!recipientRoute && document.visibilityState === 'visible') refresh()
    }
    function onRestore(event: PageTransitionEvent) {
      if (!event.persisted) return
      if (recipientRoute) setLoading(true)
      refresh()
    }

    if (!recipientRoute && 'BroadcastChannel' in window) {
      const channel = new BroadcastChannel('binbin-session')
      channel.addEventListener('message', refresh)
      sessionChannel.current = channel
    }
    window.addEventListener(SESSION_RECHECK, refresh)
    document.addEventListener('visibilitychange', onVisible)
    window.addEventListener('pageshow', onRestore)
    return () => {
      sessionChannel.current?.close()
      sessionChannel.current = null
      window.removeEventListener(SESSION_RECHECK, refresh)
      document.removeEventListener('visibilitychange', onVisible)
      window.removeEventListener('pageshow', onRestore)
    }
  }, [refresh])

  useEffect(() => {
    const request = new AbortController()
    currentLoad.current = request
    async function load() {
      try {
        if (recipientRoute) {
          const next = token ? await publicShare(token, request.signal) : undefined
          if (request.signal.aborted) return
          setShare(next)
        } else {
          const next = await loadSession(request.signal)
          if (request.signal.aborted) return
          setSession(next)
          workspaceRoute('/')
          authNeedsConfirmation.current = null
          setSignInError('')
        }
        loaded.current = true
        setLoadError('')
      } catch (error) {
        if (request.signal.aborted) return
        if (!recipientRoute && error instanceof ApiError && error.code === 'sign_in_required') {
          setSession(null)
          workspaceRoute('/login')
          setSignInError(authNeedsConfirmation.current === 'sign-in'
            ? 'Could not start your session. Check that cookies are enabled, then sign in again.'
            : '')
          authNeedsConfirmation.current = null
          loaded.current = true
          setLoadError('')
        } else if (recipientRoute && error instanceof ApiError && error.code === 'share_not_found') {
          setShare(undefined)
          loaded.current = true
          setLoadError('')
        } else if (authNeedsConfirmation.current) {
          setLoadError('Could not confirm your session. Try again.')
        } else if (recipientRoute || !loaded.current) {
          setLoadError('Could not reach Binbin. Check your connection and try again.')
        }
      } finally {
        if (!request.signal.aborted) {
          setLoading(false)
          setConfirmingSignIn(false)
        }
      }
    }
    void load()
    return () => request.abort()
  }, [reload])

  useEffect(() => {
    if (!toast) return
    const timer = window.setTimeout(() => setToast(null), 4200)
    return () => window.clearTimeout(timer)
  }, [toast])

  const copy = useCallback(async (text: string, success: string) => {
    try {
      if (navigator.clipboard) {
        await navigator.clipboard.writeText(text)
      } else {
        const field = document.createElement('textarea')
        const focus = document.activeElement
        field.value = text
        field.readOnly = true
        field.className = 'sr-only'
        field.style.position = 'fixed'
        field.style.top = '0'
        field.style.left = '0'
        document.body.append(field)
        try {
          field.select()
          if (!document.execCommand('copy')) throw new Error('Clipboard unavailable')
        } finally {
          field.remove()
          if (focus instanceof HTMLElement) focus.focus()
        }
      }
      setToast({ text: success })
      return true
    } catch {
      setToast({ text: 'Clipboard unavailable. Select and copy the link or text manually.', error: true })
      return false
    }
  }, [])

  function refreshTabs(action: 'sign-in' | 'sign-out') {
    authNeedsConfirmation.current = action
    if (action === 'sign-in') setConfirmingSignIn(true)
    setSignInError('')
    setToast(null)
    refresh()
    sessionChannel.current?.postMessage(null)
  }

  async function signOut() {
    if (!session) return
    setSigningOut(true)
    try {
      await logout(session.userId)
      refreshTabs('sign-out')
    } catch (error) {
      if (!(error instanceof ApiError && error.code === 'session_changed')) {
        setToast({ text: 'Could not sign out. Try again.', error: true })
      }
    } finally {
      setSigningOut(false)
    }
  }

  const centeredPage = !loadError && !recipientRoute && !session

  return (
    <div className="app-shell" data-centered={centeredPage || undefined}>
      {(recipientRoute || session) && (
        <>
          <a className="skip-link" href="#main-content">Skip to content</a>
          <Topbar theme={theme} onTheme={setTheme} recipient={recipientRoute} username={loadError ? undefined : session?.username} signingOut={signingOut} onLogout={signOut} />
        </>
      )}
      {loadError ? (
        <main id="main-content" className="page-frame content">
          <div className="page-heading"><h1>Connection interrupted</h1><p role="alert">{loadError}</p></div>
          <Button variant="outline" disabled={loading} onClick={() => { setLoading(true); refresh() }}>
            {loading ? 'Checking…' : 'Try again'}
          </Button>
        </main>
      ) : recipientRoute ? (
        <Recipient share={share} token={token ?? ''} loading={loading} copy={copy} />
      ) : session ? (
        <Workspace key={session.userId} ownerId={session.userId} limits={session.limits} serverNow={session.serverNow} copy={copy} notify={(text) => setToast({ text })} />
      ) : loading ? (
        <main id="main-content" className="login-page">
          <LoadingIndicator label="Opening workspace…" />
        </main>
      ) : (
        <SignIn confirming={confirmingSignIn} confirmationError={signInError} onSignIn={() => refreshTabs('sign-in')} />
      )}
      <footer className="site-footer">binbin v{__APP_VERSION__}</footer>
      <div className="toast-region" role="status" aria-live="polite">
        {toast && (
          <div className="toast" data-error={Boolean(toast.error)}>
            {toast.error ? <CircleX size={18} /> : <CircleCheck size={18} />}
            <span>{toast.text}</span>
            <Button size="icon-sm" variant="ghost" aria-label="Dismiss notification" onClick={() => setToast(null)}><X /></Button>
          </div>
        )}
      </div>
    </div>
  )
}
