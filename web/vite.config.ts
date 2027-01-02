import { svelte } from '@sveltejs/vite-plugin-svelte'
import tailwindcss from '@tailwindcss/vite'
import { defineConfig } from 'vite'
import { VitePWA } from 'vite-plugin-pwa'

const server = process.env.SONIUM_URL ?? 'http://localhost:1711'

export default defineConfig({
  plugins: [
    tailwindcss(),
    svelte(),
    VitePWA({
      registerType: 'autoUpdate',
      includeAssets: ['favicon.png', 'apple-touch-icon.png', 'pwa-512x512.png'],
      manifest: {
        name: 'Sonium',
        short_name: 'Sonium',
        description: 'Multiroom audio control',
        theme_color: '#0b0b0e',
        background_color: '#0b0b0e',
        display: 'standalone',
        start_url: '/',
        icons: [
          { src: 'pwa-192x192.png', sizes: '192x192', type: 'image/png' },
          { src: 'pwa-512x512.png', sizes: '512x512', type: 'image/png', purpose: 'any maskable' },
        ],
      },
      workbox: {
        navigateFallback: 'index.html',
        // Everything that the server answers itself.
        navigateFallbackDenylist: [/^\/(api|metrics|health)/],
      },
    }),
  ],
  build: {
    outDir: 'dist',
    target: 'es2022',
  },
  server: {
    proxy: { '/api': { target: server, ws: true, changeOrigin: true } },
  },
})
