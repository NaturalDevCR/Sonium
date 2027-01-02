type Question = { text: string; action: string; answer: (yes: boolean) => void }

export const question = $state<{ current: Question | null }>({ current: null })

/** Asks before something that cannot be taken back easily. */
export function ask(text: string, action: string): Promise<boolean> {
  return new Promise((resolve) => {
    question.current = {
      text,
      action,
      answer: (yes) => {
        question.current = null
        resolve(yes)
      },
    }
  })
}
