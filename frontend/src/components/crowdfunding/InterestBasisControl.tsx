import { useTranslation } from 'react-i18next'
import { SegmentedControl, SegmentedControlItem } from '@astryxdesign/core/SegmentedControl'
import { useAppStore, type InterestBasis } from '@/stores/app-store'

/** Whether the loans' interest reads gross or net of tax: one choice for every screen that shows it. */
export function InterestBasisControl() {
  const { t } = useTranslation()
  const basis = useAppStore(s => s.interestBasis)
  const setBasis = useAppStore(s => s.setInterestBasis)
  return (
    <SegmentedControl label={t('crowdfunding.basis.label')} value={basis} onChange={v => setBasis(v as InterestBasis)} size="sm">
      <SegmentedControlItem value="gross" label={t('crowdfunding.basis.gross')} />
      <SegmentedControlItem value="net" label={t('crowdfunding.basis.net')} />
    </SegmentedControl>
  )
}
