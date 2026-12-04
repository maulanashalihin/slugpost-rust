/**
 * Must be the FIRST import in builder.tsx. Pins the builder UI to English
 * before any vendor module evaluates t() — section-kind names etc. are
 * translated once at module load (see vendor builder/i18n.ts). Importing
 * only i18n (+host, no t() calls) keeps this side-effect safe.
 */
import { setLocale } from './vendor/builder/builder/i18n'

setLocale('en_US')
