import { describe, expect, it } from 'vitest'
import type { CrowdfundingInstalment, CrowdfundingLoan } from '@/types/api'
import { givesNetInterest, netInstalment, netLoan, netMonth } from './net-interest'

const loan = (partial: Partial<CrowdfundingLoan>): CrowdfundingLoan => ({
  id: 1, provider: 'BIENPRETER', product: 'OPERATION', name: 'Projet 1', investedEur: 1000, capitalRepaidEur: 1000,
  remainingEur: 0, interestEur: 100, bonusEur: 0, penaltyEur: 0, gainEur: 100, gainPercent: 10, realizedEur: 100,
  netInterestEur: 70, repaid: true, late: false, lastSyncedAt: '2026-01-15T10:00:00Z', ...partial,
})
const line = (partial: Partial<CrowdfundingInstalment>): CrowdfundingInstalment => ({
  status: 'Versée', paid: true, overdue: false, extended: false, amountEur: 110, capitalEur: 100, interestEur: 10,
  netInterestEur: 7, ...partial,
})

describe('net interest', () => {
  it('is offered only when every loan that paid interest gives it', () => {
    expect(givesNetInterest([])).toBe(false)
    expect(givesNetInterest([loan({ netInterestEur: undefined })])).toBe(false)
    expect(givesNetInterest([loan({}), loan({ netInterestEur: undefined })])).toBe(false)
    // Nothing received yet: gross and net are both 0.
    expect(givesNetInterest([loan({}), loan({ interestEur: 0, netInterestEur: undefined })])).toBe(true)
  })

  it('counts in the gain, its percentage and the realized amount of a loan', () => {
    expect(netLoan(loan({}))).toMatchObject({ interestEur: 70, gainEur: 70, gainPercent: 7, realizedEur: 70 })
    // A default: 200 of capital lost.
    expect(netLoan(loan({ realizedEur: -100 })).realizedEur).toBe(-130)
  })

  it('counts in what an instalment pays, unknown when not given', () => {
    expect(netInstalment(line({}))).toMatchObject({ amountEur: 107, capitalEur: 100, interestEur: 7 })
    const unknown = netInstalment(line({ netInterestEur: undefined }))
    expect([unknown.amountEur, unknown.interestEur]).toEqual([undefined, undefined])
    const capitalOnly = line({ amountEur: 100, interestEur: 0, netInterestEur: undefined })
    expect(netInstalment(capitalOnly)).toEqual(capitalOnly)
  })

  it('marks a month partial when a payment gave no net amount', () => {
    const month = { month: '2026-01', capitalEur: 100, gainEur: 10 }
    expect(netMonth({ ...month, netGainEur: 7 })).toMatchObject({ gainEur: 7, gainPartial: false })
    expect(netMonth(month)).toMatchObject({ gainEur: 0, gainPartial: true })
  })
})
