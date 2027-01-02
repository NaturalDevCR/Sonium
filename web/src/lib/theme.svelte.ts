export type Theme = 'light' | 'dark' | 'auto'

const dark = matchMedia('(prefers-color-scheme: dark)')

class ThemeState {
  choice = $state<Theme>((localStorage.getItem('theme') as Theme) ?? 'auto')

  apply = () => {
    const isDark = this.choice === 'dark' || (this.choice === 'auto' && dark.matches)
    document.documentElement.dataset.theme = isDark ? 'dark' : 'light'
  }

  set(choice: Theme) {
    this.choice = choice
    localStorage.setItem('theme', choice)
    this.apply()
  }
}

export const theme = new ThemeState()
theme.apply()
dark.addEventListener('change', theme.apply)
