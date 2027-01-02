import type { Finding, FindingCode, SpeakerCheck } from './api'

type Text = readonly [string, string]
/** Chooses the language, see `pick`. */
type Pick = (text: Text) => string

/** What the server finds, in English and Spanish. Measurements are filled in. */
export const FINDINGS: Record<FindingCode, { title: Text; why: Text }> = {
  late_audio: {
    title: ['Audio arrives too late', 'El audio llega tarde'],
    why: [
      'In {share} % of the time something was missing. Its delay varied by up to {jitter_ms} ms, and the buffer has {buffer_ms} ms. {others}The likely cause is the Wi-Fi or the network of this speaker: try a cable or a better place, or give the source a larger buffer.',
      'Faltó audio en el {share} % del tiempo. El retraso varió hasta {jitter_ms} ms y el búfer es de {buffer_ms} ms. {others}Lo más probable es el Wi-Fi o la red de este altavoz: prueba con cable, otra ubicación o un búfer mayor en la fuente.',
    ],
  },
  device_slow: {
    title: ['The device cannot keep up', 'El equipo no da abasto'],
    why: [
      'In {share} % of the time the sound card was not served in time, although the audio had arrived. The device is probably overloaded, or its sound card or power supply has a problem.',
      'En el {share} % del tiempo la tarjeta de sonido no recibió el audio a tiempo, aunque había llegado. El equipo puede estar sobrecargado, o fallar su tarjeta de sonido o su alimentación.',
    ],
  },
  out_of_sync: {
    title: ['Plays out of step', 'Suena desfasado'],
    why: [
      'It plays {error_ms} ms away from its schedule. Its own latency correction is {latency_ms} ms. Check that correction, and then whether the device is busy.',
      'Suena a {error_ms} ms de su momento. Su corrección de latencia es de {latency_ms} ms. Revisa esa corrección y después si el equipo está ocupado.',
    ],
  },
  unstable_connection: {
    title: ['Keeps losing the connection', 'Pierde la conexión una y otra vez'],
    why: [
      'It reconnected {reconnects} times in {minutes} minutes. Look at its Wi-Fi and its power supply.',
      'Se reconectó {reconnects} veces en {minutes} minutos. Revisa su Wi-Fi y su alimentación.',
    ],
  },
  dsp_failed: {
    title: ['The processing does not work', 'El procesado no funciona'],
    why: ['The speaker says: {error}', 'El altavoz dice: {error}'],
  },
  client_outdated: {
    title: ['Old version of Sonium', 'Versión antigua de Sonium'],
    why: [
      'The speaker has {version} and the server {server}. Update the client on that device to get all functions.',
      'El altavoz tiene la {version} y el servidor la {server}. Actualiza el cliente en ese equipo para tener todas las funciones.',
    ],
  },
  source_interrupted: {
    title: ['All speakers drop out together', 'Todos los altavoces se cortan a la vez'],
    why: [
      'In {share} % of the time audio was missing on all {speakers} speakers at the same moments. So it is not their Wi-Fi: the source delivers irregularly, or the server or its network is busy.',
      'En el {share} % del tiempo faltó audio en los {speakers} altavoces en los mismos momentos. No es su Wi-Fi: la fuente entrega a saltos, o el servidor o su red están ocupados.',
    ],
  },
  source_failing: {
    title: ['The source does not work', 'La fuente no funciona'],
    why: ['Its last message was: {error}', 'Su último mensaje fue: {error}'],
  },
  source_program_missing: {
    title: ['The program of the source is missing', 'Falta el programa de la fuente'],
    why: [
      '{program} is not on the server. Install it, or correct its path in the source.',
      '{program} no está en el servidor. Instálalo o corrige su ruta en la fuente.',
    ],
  },
  source_not_permitted: {
    title: [
      'The program of the source cannot run',
      'El programa de la fuente no se puede ejecutar',
    ],
    why: [
      '{path} is not executable. Allow it with chmod +x on the server.',
      '{path} no es ejecutable. Permítelo con chmod +x en el servidor.',
    ],
  },
  source_path_missing: {
    title: ['The file of the source is missing', 'Falta el archivo de la fuente'],
    why: [
      '{path} does not exist. The program that plays into it has to create it first.',
      '{path} no existe. El programa que reproduce en él tiene que crearlo antes.',
    ],
  },
  zone_without_source: {
    title: ['The zone has no source', 'La zona no tiene fuente'],
    why: [
      'It is set to “{source}”, which is not in the configuration. Choose another source for it.',
      'Está puesta en «{source}», que no está en la configuración. Elige otra fuente para ella.',
    ],
  },
  disk_low: {
    title: ['The disk is almost full', 'El disco está casi lleno'],
    why: [
      '{free_mb} MB are left. Without space the server cannot save changes or backups. Its log takes {log_mb} MB.',
      'Quedan {free_mb} MB. Sin espacio, el servidor no puede guardar cambios ni copias. Su registro ocupa {log_mb} MB.',
    ],
  },
  restart_pending: {
    title: ['The configuration waits for a restart', 'La configuración espera un reinicio'],
    why: [
      'The file has changed since the server started, and the server still uses the old one.',
      'El archivo ha cambiado desde que arrancó el servidor, que sigue usando el anterior.',
    ],
  },
  restore_rolled_back: {
    title: ['A backup could not be restored', 'No se pudo restaurar una copia'],
    why: [
      'The server did not start with it and returned to the files from before. Reason: {error}',
      'El servidor no arrancó con ella y volvió a los archivos anteriores. Motivo: {error}',
    ],
  },
}

const OTHERS: Text = [
  'Other speakers with the same source are fine ({count}). ',
  'Otros altavoces con la misma fuente van bien ({count}). ',
]

const fill = (text: string, values: Record<string, unknown>) =>
  text.replace(/\{(\w+)\}/g, (_, name) => String(values[name] ?? '–'))

export const findingTitle = (f: Finding, pick: Pick) => {
  const known = FINDINGS[f.code]
  return known ? pick(known.title) : f.code
}

export function explain(f: Finding, pick: Pick): string {
  const known = FINDINGS[f.code]
  if (!known) return f.code
  const { bad_intervals: bad, intervals, others_fine: fine } = f.evidence
  const share = intervals ? Math.max(1, Math.round((100 * Number(bad)) / Number(intervals))) : '–'
  const others = fine ? fill(pick(OTHERS), { count: fine }) : ''
  return fill(pick(known.why), { ...f.evidence, share, others })
}

/** The result of watching a zone. */
export function verdict(speakers: SpeakerCheck[], findings: Finding[]): 'good' | 'bad' | 'silent' {
  if (findings.length) return 'bad'
  return speakers.some((s) => s.intervals > 0) ? 'good' : 'silent'
}
