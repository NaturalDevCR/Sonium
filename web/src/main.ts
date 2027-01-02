import { createApp }  from 'vue';
import { createPinia } from 'pinia';
import piniaPersistedstate from 'pinia-plugin-persistedstate';
import { router }      from './router';
import App             from './App.vue';

import './assets/main.css';

// After a server update this page may ask for files of the previous build.
// Load the new page, but not over and over if that does not help.
window.addEventListener('vite:preloadError', (event) => {
  const last = Number(sessionStorage.getItem('sonium-reloaded-at'));
  if (Date.now() - last < 60_000) return;
  sessionStorage.setItem('sonium-reloaded-at', String(Date.now()));
  event.preventDefault();
  location.reload();
});

const pinia = createPinia();
pinia.use(piniaPersistedstate);

createApp(App)
  .use(pinia)
  .use(router)
  .mount('#app');
