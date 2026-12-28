import { createApp } from 'vue'
import App from './App.vue'
import './styles.css'
import './desktop.css'
import { initializeTheme } from './state/theme'

initializeTheme()
createApp(App).mount('#app')
