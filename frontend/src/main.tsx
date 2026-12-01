import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import '@fontsource-variable/geist'
import '@fontsource-variable/jetbrains-mono'
import './styles/index.css'
import { App } from './app/app'

try {
  if (localStorage.getItem('binbin-theme') === 'dark') {
    document.documentElement.classList.add('dark')
    document.documentElement.style.colorScheme = 'dark'
  }
} catch { /* Default light theme applies. */ }

createRoot(document.getElementById('root')!).render(<StrictMode><App /></StrictMode>)
