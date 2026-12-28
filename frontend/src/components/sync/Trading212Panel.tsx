import { useState } from 'react'
import { useTranslation } from 'react-i18next'
import { toast } from 'sonner'
import { Text } from '@astryxdesign/core/Text'
import { ConfirmDialog } from '@/components/shared/ConfirmDialog'
import {
  ConnectorField, ConnectorNote, ConnectorSessionActions, ConnectorSignInCancel, ConnectorStatus, ConnectorSubmit,
} from './ConnectorControls'
import { ConnectorErrorCard } from './ConnectorDiagnostic'
import {
  useConnectTrading212,
  useDisconnectTrading212,
  useSyncTrading212,
  useTrading212Status,
} from '@/features/sync/hooks'
import { useSignInAgain } from '@/features/sync/sign-in-again'
import { formatTrading212Error } from '@/lib/errors'
import { formatDateTime } from '@/lib/utils'

interface Trading212PanelProps {
  onConnected?: () => void
}

export function Trading212Panel({ onConnected }: Trading212PanelProps = {}) {
  const { t } = useTranslation()

  const [apiKey, setApiKey] = useState('')
  const [apiSecret, setApiSecret] = useState('')
  const [error, setError] = useState<string | null>(null)
  const [showDisconnectConfirm, setShowDisconnectConfirm] = useState(false)

  const { data: status, isLoading: statusLoading, error: statusError, refetch } = useTrading212Status()

  const isConnected = status?.connected ?? false
  const needsReauth = status?.status === 'REAUTH_REQUIRED'
  const lastSyncFailed = status?.status === 'ERROR'
  const signIn = useSignInAgain(isConnected)

  const connectMutation = useConnectTrading212()
  const syncMutation = useSyncTrading212()
  const disconnectMutation = useDisconnectTrading212()

  function handleConnect(e: React.FormEvent) {
    e.preventDefault()
    if (!apiKey.trim()) return
    setError(null)
    connectMutation.mutate({ apiKey: apiKey.trim(), apiSecret: apiSecret.trim() }, {
      onSuccess: () => {
        setApiKey('')
        setApiSecret('')
        toast.success(t('sync.trading212.syncedToast'))
        signIn.done()
        onConnected?.()
      },
      onError: (err) => setError(formatTrading212Error(err, t, 'sync.trading212.errors.connectFailed')),
    })
  }

  if (statusLoading) {
    return <Text type="supporting" color="secondary">{t('common.loading')}</Text>
  }
  if (!status && statusError) {
    return (
      <ConnectorErrorCard
        message={formatTrading212Error(statusError, t, 'sync.trading212.errors.statusFailed')}
        onRetry={() => void refetch()}
      />
    )
  }

  const historyNote = status?.historyRunning ? 'historyRunning'
    : status?.historyStatus === 'FORBIDDEN' ? 'historyForbidden'
      : status?.historyStatus === 'FAILED' ? 'historyFailed' : null

  return (
    <div className="flex flex-col gap-6">
      <ConnectorStatus
        connected={isConnected}
        activeLabel={t('sync.trading212.connected')}
        attention={!isConnected ? undefined
          : needsReauth ? { label: t('sync.trading212.statusReauth'), severity: 'warning' }
            : lastSyncFailed ? { label: t('sync.trading212.statusError'), severity: 'error' } : undefined}
        scope={t('sync.trading212.intro')}
        unverified
      >
        {isConnected && status && (
          <ConnectorNote>
            {status.lastSyncedAt
              ? `${t('common.labelColon', { label: t('sync.trading212.lastSync') })} ${formatDateTime(status.lastSyncedAt)}`
              : t('sync.trading212.neverSynced')}
          </ConnectorNote>
        )}
        {isConnected && historyNote && <ConnectorNote>{t(`sync.trading212.${historyNote}`)}</ConnectorNote>}
      </ConnectorStatus>

      {error && <ConnectorErrorCard message={error} />}

      {(!signIn.connected || needsReauth) && (
        <form onSubmit={handleConnect} className="flex flex-col gap-4">
          <Text type="supporting" color="secondary">
            {t(needsReauth ? 'sync.trading212.reauthHint' : 'sync.trading212.setupHint')}
          </Text>
          <ConnectorField
            id="trading212-key" kind="password" label={t('sync.trading212.apiKey')}
            value={apiKey} onChange={setApiKey}
          />
          <ConnectorField
            id="trading212-secret" kind="password" label={t('sync.trading212.apiSecret')}
            required={false} hint={t('sync.trading212.apiSecretHint')}
            value={apiSecret} onChange={setApiSecret}
          />
          <ConnectorSubmit
            busy={connectMutation.isPending}
            label={t(isConnected ? 'sync.trading212.reconnect' : 'sync.trading212.connect')}
          />
        </form>
      )}

      {signIn.cancel && !needsReauth && !connectMutation.isPending && (
        <ConnectorSignInCancel onCancel={() => { setError(null); signIn.close() }} />
      )}

      {signIn.connected && (
        <ConnectorSessionActions
          translationPrefix="sync.trading212"
          syncing={syncMutation.isPending}
          disconnecting={connectMutation.isPending || disconnectMutation.isPending}
          disconnectLabel={t('sync.trading212.disconnect')}
          onSync={needsReauth ? undefined : () => syncMutation.mutate(undefined, {
            onSuccess: () => {
              setError(null)
              toast.success(t('sync.trading212.syncedToast'))
            },
            onError: (err: unknown) => setError(formatTrading212Error(err, t, 'sync.trading212.errors.syncFailed')),
          })}
          // A key that lacks a permission is replaced, never edited.
          onSignInAgain={!needsReauth && (error || lastSyncFailed || status?.historyStatus === 'FORBIDDEN')
            ? () => { setError(null); signIn.start() } : undefined}
          onDisconnect={() => setShowDisconnectConfirm(true)}
        />
      )}

      <Text type="supporting" color="secondary">{t('sync.trading212.scopeNote')}</Text>

      <ConfirmDialog
        open={showDisconnectConfirm}
        onOpenChange={setShowDisconnectConfirm}
        title={t('sync.trading212.disconnect')}
        description={t('sync.trading212.disconnectConfirm')}
        onConfirm={() => disconnectMutation.mutate(undefined, {
          onSuccess: () => {
            setShowDisconnectConfirm(false)
            setError(null)
          },
          onError: (err: unknown) => {
            setShowDisconnectConfirm(false)
            setError(formatTrading212Error(err, t, 'sync.trading212.errors.disconnectFailed'))
          },
        })}
        loading={disconnectMutation.isPending}
      />
    </div>
  )
}
