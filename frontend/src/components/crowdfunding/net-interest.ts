import type { CrowdfundingInstalment, CrowdfundingLoan, LoanRepaymentMonth } from '@/types/api'

/** To the cent: a difference of cents never shows a float residue. */
const cents = (value: number) => Math.round(value * 100) / 100 || 0

/** `value` with the interest in it counted net of tax instead of gross. */
const swap = (value: number, gross: number, net: number) => cents(value - gross + net)

/**
 * Whether an account's loans can be read net of tax: their platform gives the net interest, for
 * every loan that paid some. A loan left out would make the totals part gross, part net.
 */
export function givesNetInterest(loans: CrowdfundingLoan[]): boolean {
  return loans.some(loan => loan.netInterestEur != null)
    && loans.every(loan => loan.netInterestEur != null || loan.interestEur === 0)
}

/** The loan with its interest, and all that is made of it, net of tax. */
export function netLoan<T extends CrowdfundingLoan>(loan: T): T {
  const net = loan.netInterestEur ?? 0
  return {
    ...loan,
    interestEur: net,
    gainEur: net,
    gainPercent: loan.investedEur > 0 ? net * 100 / loan.investedEur : undefined,
    realizedEur: loan.realizedEur != null ? swap(loan.realizedEur, loan.interestEur, net) : undefined,
  }
}

/** The instalment net of tax; its interest and its amount are unknown when the platform gives no net one. */
export function netInstalment<T extends CrowdfundingInstalment>(line: T): T {
  if (line.interestEur === 0) return line
  const { netInterestEur: net, interestEur: gross, amountEur: amount } = line
  return {
    ...line,
    interestEur: net,
    amountEur: net != null && gross != null && amount != null ? swap(amount, gross, net) : undefined,
  }
}

/** The month's gains net of tax, marked partial when a payment of the month gave no net amount. */
export function netMonth(month: LoanRepaymentMonth): LoanRepaymentMonth {
  if (month.gainEur === 0) return month
  return { ...month, gainEur: month.netGainEur ?? 0, gainPartial: month.gainPartial || month.netGainEur == null }
}
