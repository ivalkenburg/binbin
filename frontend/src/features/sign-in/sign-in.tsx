import { useState, type FormEvent } from 'react'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { login } from '@/lib/api'

export function SignIn({ confirming, confirmationError, onSignIn }: {
  confirming: boolean
  confirmationError: string
  onSignIn: () => void
}) {
  const [pending, setPending] = useState(false)
  const [error, setError] = useState('')
  const busy = pending || confirming
  const message = error || (busy ? '' : confirmationError)
  async function submit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault()
    if (busy) return
    const form = new FormData(event.currentTarget)
    setPending(true)
    setError('')
    try {
      await login(String(form.get('username')), String(form.get('password')))
      onSignIn()
    } catch (error) {
      setError(error instanceof Error ? error.message : 'Sign-in failed. Try again.')
    } finally {
      setPending(false)
    }
  }

  return (
    <main id="main-content" className="login-page">
      <form className="surface login-form" aria-labelledby="sign-in-heading" onSubmit={submit}>
        <h1 id="sign-in-heading">Sign in</h1>
        <fieldset className="login-fields" disabled={busy}>
          <div className="login-field">
            <label htmlFor="username">Username</label>
            <Input id="username" name="username" autoComplete="username" autoCapitalize="none" spellCheck={false} required maxLength={64} autoFocus />
          </div>
          <div className="login-field">
            <label htmlFor="password">Password</label>
            <Input id="password" name="password" type="password" autoComplete="current-password" required maxLength={1024} />
          </div>
          {message && <p className="action-error" role="alert">{message}</p>}
          <Button type="submit">{busy ? 'Signing in…' : 'Sign in'}</Button>
        </fieldset>
      </form>
    </main>
  )
}
