import { t } from './i18n'

/** A stored status that is not visible on the site yet (never published). */
export function isUnpublished(status: string | undefined): boolean {
  return status === 'draft' || status === 'auto-draft'
}

export type StatusTone = 'live' | 'pending' | 'draft'

/**
 * The page's real status for the top bar (BuilderHost.pageStatus) plus whether it has unpublished
 * changes. Unknown status (a host without pageStatus): labelled by unpublished changes only.
 */
export function statusLabel(status: string | undefined, dirty: boolean): { text: string; tone: StatusTone } {
  const changes = (base: string) => (dirty ? t('{status} · unpublished changes', { status: base }) : base)
  switch (status) {
    case undefined:
    case '':
      return dirty ? { text: t('Draft'), tone: 'draft' } : { text: t('Published'), tone: 'live' }
    case 'publish':
      return { text: changes(t('Published')), tone: dirty ? 'pending' : 'live' }
    case 'private':
      return { text: changes(t('Private')), tone: dirty ? 'pending' : 'live' }
    case 'future':
      return { text: changes(t('Scheduled')), tone: 'pending' }
    case 'pending':
      return { text: changes(t('Pending review')), tone: 'pending' }
    default:
      return { text: t('Draft'), tone: 'draft' }
  }
}

/** The publish button's label when there is nothing new to publish (status already reached). */
export function doneLabel(status: string | undefined): string {
  switch (status) {
    case 'future':
      return t('Scheduled')
    case 'pending':
      return t('Pending review')
    default:
      return t('Published')
  }
}
