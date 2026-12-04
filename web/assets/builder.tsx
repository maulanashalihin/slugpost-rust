import './builder-boot'
import './builder-host'
import { StrictMode } from 'react'
import { createRoot } from 'react-dom/client'
import Builder from './vendor/builder/builder/Builder'
import { MediaDialog } from './media-dialog'
import './builder.css'

const root = document.getElementById('root')
if (root) {
  createRoot(root).render(
    <StrictMode>
      <Builder />
      <MediaDialog />
    </StrictMode>,
  )
}
