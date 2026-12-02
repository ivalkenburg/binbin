import { LoaderCircle } from 'lucide-react'

export function LoadingIndicator({ label }: { label: string }) {
  return (
    <div className="loading-indicator" role="status">
      <LoaderCircle size={16} aria-hidden="true" />
      <span>{label}</span>
    </div>
  )
}
