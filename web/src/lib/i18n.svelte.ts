import { texts } from './texts'

export type Key = keyof typeof texts
/** The languages of the interface, each with its own name. */
export const LANGUAGES = { en: 'English', es: 'Español' }
export type Code = keyof typeof LANGUAGES

const stored = localStorage.getItem('lang')

class Lang {
  code = $state<Code>(
    stored === 'en' || stored === 'es'
      ? stored
      : navigator.language.toLowerCase().startsWith('es')
        ? 'es'
        : 'en',
  )

  set(code: Code) {
    this.code = code
    localStorage.setItem('lang', code)
    document.documentElement.lang = code
  }
}

export const lang = new Lang()
document.documentElement.lang = lang.code

/** The text for the language of the reader, for texts that are not in the big list. */
export const pick = (text: readonly [string, string]) => text[lang.code === 'es' ? 1 : 0]

export function t(key: Key, params?: Record<string, string | number>): string {
  const text = pick(texts[key])
  return params ? text.replace(/\{(\w+)\}/g, (_, name) => String(params[name] ?? '')) : text
}
