import type { KindVariants } from './types'
import { t } from '../i18n'

export const CTA: KindVariants = {
  kind: 'cta',
  fields: [],
  variants: [{ id: 'default', name: t('Centered call'), tags: ['Modern'], blurb: t('A heading, a description and two buttons.') }],
}
