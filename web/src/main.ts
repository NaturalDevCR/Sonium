import { mount } from 'svelte'
import './app.css'
import './lib/theme.svelte'
import App from './App.svelte'

// After an update of the server this page may ask for files of the previous one.
// Load the new page, but not over and over if that does not help.
addEventListener('vite:preloadError', (event) => {
  const last = Number(sessionStorage.getItem('reloaded-at'))
  if (Date.now() - last < 60_000) return
  sessionStorage.setItem('reloaded-at', String(Date.now()))
  event.preventDefault()
  location.reload()
})

mount(App, { target: document.getElementById('app')! })
