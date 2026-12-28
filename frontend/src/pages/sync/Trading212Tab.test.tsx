import '@testing-library/jest-dom/vitest'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { fireEvent, render, screen } from '@testing-library/react'
import { beforeEach, describe, expect, it, vi } from 'vitest'

const { apiGet, apiPost, apiDelete } = vi.hoisted(() => ({
  apiGet: vi.fn(),
  apiPost: vi.fn(),
  apiDelete: vi.fn(),
}))

vi.mock('@/lib/api-client', () => ({ api: { get: apiGet, post: apiPost, delete: apiDelete } }))
vi.mock('react-i18next', () => ({ useTranslation: () => ({ t: (key: string) => key }) }))
vi.mock('sonner', () => ({ toast: { success: vi.fn(), error: vi.fn() } }))

const { Trading212Tab } = await import('./Trading212Tab')
const { ACCOUNT_VIEWS, syncKeys } = await import('@/features/sync/keys')

const DISCONNECTED = { connected: false, status: null, lastSyncedAt: null, historyStatus: null, historyRunning: false }
const CONNECTED = { ...DISCONNECTED, connected: true, status: 'CONNECTED', historyStatus: 'COMPLETE' }

function renderTab(status: object) {
  apiGet.mockResolvedValue({ data: status })
  const client = new QueryClient({ defaultOptions: { queries: { retry: false }, mutations: { retry: false } } })
  render(<QueryClientProvider client={client}><Trading212Tab /></QueryClientProvider>)
  return client
}

function submitKey() {
  fireEvent.change(screen.getByLabelText('sync.trading212.apiKey'), { target: { value: ' key ' } })
  fireEvent.change(screen.getByLabelText(/^sync\.trading212\.apiSecret/), { target: { value: ' secret ' } })
  fireEvent.click(screen.getByRole('button', { name: 'sync.trading212.connect' }))
}

describe('Trading212Tab', () => {
  beforeEach(() => {
    apiGet.mockReset()
    apiPost.mockReset()
    apiDelete.mockReset()
  })

  it('sends the trimmed key and secret, typed in hidden fields', async () => {
    apiPost.mockResolvedValue({ data: null })
    renderTab(DISCONNECTED)
    expect(await screen.findByLabelText(/^sync\.trading212\.apiSecret/)).toHaveAttribute('type', 'password')
    expect(screen.getByText('sync.unverifiedConnector')).toBeInTheDocument()
    submitKey()
    await vi.waitFor(() =>
      expect(apiPost).toHaveBeenCalledWith('/trading212/connect', { apiKey: 'key', apiSecret: 'secret' }),
    )
  })

  it('takes a key that came without a secret', async () => {
    apiPost.mockResolvedValue({ data: null })
    renderTab(DISCONNECTED)
    fireEvent.change(await screen.findByLabelText('sync.trading212.apiKey'), { target: { value: 'key' } })
    expect(screen.getByLabelText(/^sync\.trading212\.apiSecret/)).not.toBeRequired()
    fireEvent.click(screen.getByRole('button', { name: 'sync.trading212.connect' }))
    await vi.waitFor(() =>
      expect(apiPost).toHaveBeenCalledWith('/trading212/connect', { apiKey: 'key', apiSecret: '' }),
    )
  })

  it('translates a refusal instead of showing the detail of the server', async () => {
    apiPost.mockRejectedValue({ response: { status: 422, data: { code: 'PERMISSION_MISSING', detail: 'English detail' } } })
    renderTab(DISCONNECTED)
    await screen.findByLabelText('sync.trading212.apiKey')
    submitKey()
    expect(await screen.findByText('sync.trading212.errors.permissionMissing')).toBeInTheDocument()
    expect(screen.queryByText('English detail')).not.toBeInTheDocument()
  })

  it('syncs when connected', async () => {
    apiPost.mockResolvedValue({ data: null })
    renderTab(CONNECTED)
    fireEvent.click(await screen.findByRole('button', { name: 'sync.trading212.sync' }))
    await vi.waitFor(() => expect(apiPost).toHaveBeenCalledWith('/trading212/sync'))
    expect(screen.queryByLabelText('sync.trading212.apiKey')).not.toBeInTheDocument()
  })

  it('asks for a new key instead of syncing once the stored one is refused', async () => {
    renderTab({ ...CONNECTED, status: 'REAUTH_REQUIRED' })
    expect(await screen.findByLabelText('sync.trading212.apiKey')).toBeInTheDocument()
    expect(screen.queryByRole('button', { name: 'sync.trading212.sync' })).not.toBeInTheDocument()
  })

  it('refreshes the accounts once the background history has landed', async () => {
    const synced = { ...CONNECTED, lastSyncedAt: '2026-01-01T00:00:00Z' }
    const client = renderTab({ ...synced, historyRunning: true })
    await screen.findByText('sync.trading212.historyRunning')
    const invalidate = vi.spyOn(client, 'invalidateQueries')
    client.setQueryData(syncKeys.trading212(), synced)
    await vi.waitFor(() => expect(invalidate).toHaveBeenCalledWith({ queryKey: ACCOUNT_VIEWS[0] }))
  })

  it.each([
    [{ historyRunning: true }, 'historyRunning'],
    [{ historyStatus: 'FORBIDDEN' }, 'historyForbidden'],
    [{ historyStatus: 'FAILED' }, 'historyFailed'],
  ])('says what became of the history: %o', async (history, note) => {
    renderTab({ ...CONNECTED, ...history })
    expect(await screen.findByText(`sync.trading212.${note}`)).toBeInTheDocument()
  })
})
