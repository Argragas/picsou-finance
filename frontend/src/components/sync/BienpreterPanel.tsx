import { EnvelopeSimple } from '@phosphor-icons/react'
import { SidecarSessionPanel } from '@/components/sync/SidecarSessionPanel'

interface BienpreterPanelProps {
  onConnected?: () => void
}

/** Bienprêter: e-mail and password, then a code when the member turned the second factor on. */
export function BienpreterPanel({ onConnected }: BienpreterPanelProps = {}) {
  return (
    <SidecarSessionPanel
      provider="bienpreter"
      translationPrefix="sync.bienpreter"
      fieldIdPrefix="bienpreter"
      loginIcon={EnvelopeSimple}
      unverified
      otpRetryable
      onConnected={onConnected}
    />
  )
}
