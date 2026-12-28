import '@testing-library/jest-dom/vitest'
import { QueryClient, QueryClientProvider } from '@tanstack/react-query'
import { fireEvent, render, screen, waitFor } from '@testing-library/react'
import { expect, it, vi } from 'vitest'

const { apiGet, apiPost } = vi.hoisted(() => ({ apiGet: vi.fn(), apiPost: vi.fn() }))

vi.mock('@/lib/api-client', () => ({ api: { get: apiGet, post: apiPost, delete: vi.fn() } }))

vi.mock('react-i18next', () => ({
  useTranslation: () => ({ t: (key: string) => key }),
}))

const { BricksPanel } = await import('./BricksPanel')

const DISCONNECTED = {
  isActive: false,
  syncStatus: 'IDLE',
  lastSyncStartedAt: null,
  lastSyncCompletedAt: null,
  lastSyncError: null,
}

it('asks for the e-mailed code, and keeps asking after a wrong one', async () => {
  apiGet.mockResolvedValue({ data: DISCONNECTED })
  apiPost.mockImplementation((url: string) =>
    url === '/bricks/auth/initiate'
      ? Promise.resolve({ data: { processId: 'p1', mfaRequired: true, mfaType: 'OTP' } })
      : Promise.reject({ isAxiosError: true, response: { status: 422, data: { code: 'INVALID_OTP' } } }))
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false }, mutations: { retry: false } },
  })
  render(<QueryClientProvider client={client}><BricksPanel /></QueryClientProvider>)

  fireEvent.change(await screen.findByLabelText(/sync\.bricks\.login/), { target: { value: 'member@example.com' } })
  fireEvent.change(screen.getByLabelText(/sync\.bricks\.password/), { target: { value: 'not-a-password' } })
  fireEvent.click(screen.getByText('sync.bricks.connect'))

  fireEvent.change(await screen.findByLabelText(/sync\.bricks\.otpCode/), { target: { value: '000000' } })
  fireEvent.click(screen.getByText('sync.bricks.validate'))

  expect(await screen.findByText('sync.bricks.errors.invalidCode')).toBeInTheDocument()
  expect(screen.getByLabelText(/sync\.bricks\.otpCode/)).toBeInTheDocument()
  await waitFor(() => expect(apiPost).toHaveBeenCalledWith(
    '/bricks/auth/complete', { processId: 'p1', code: '000000' }))
})
