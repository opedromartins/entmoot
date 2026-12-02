import { useEffect, useState, type ReactNode } from 'react';
import { api, SYSTEM, type Meeting, type Segment, type Settings, type Status } from './api';

/** A microphone, drawn like the rest of the app's icons. */
export function MicIcon(props: { size?: number }) {
  const s = props.size ?? 18;
  return (
    <svg aria-hidden="true" width={s} height={s} viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
      <rect x="9" y="3" width="6" height="11" rx="3" />
      <path d="M5 11a7 7 0 0 0 14 0M12 18v3" />
    </svg>
  );
}

/** How a dictation shows its text: each phrase on its own, or run together in one block. */
export type DictationLayout = 'separate' | 'group';

/** The time of day, as the dictation's text shows it. */
export function wallClock(ms: number): string {
  return new Date(ms).toLocaleTimeString('pt-BR', { hour: '2-digit', minute: '2-digit', second: '2-digit' });
}

/** Two buttons, one for each way of laying the text out. */
export function LayoutToggle(props: { value: DictationLayout; onChange: (layout: DictationLayout) => void }) {
  const icon = (children: ReactNode) => (
    <svg aria-hidden="true" width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" strokeWidth="2" strokeLinecap="round" strokeLinejoin="round">
      {children}
    </svg>
  );
  return (
    <div className="seg" role="group" aria-label="Como mostrar o texto">
      <button aria-pressed={props.value === 'separate'} aria-label="Separado por frase" title="Separado por frase" onClick={() => props.onChange('separate')}>
        {icon(
          <>
            <rect x="4" y="4" width="16" height="6" rx="1.5" />
            <rect x="4" y="14" width="16" height="6" rx="1.5" />
          </>,
        )}
      </button>
      <button aria-pressed={props.value === 'group'} aria-label="Agrupado em um bloco" title="Agrupado em um bloco" onClick={() => props.onChange('group')}>
        {icon(
          <>
            <rect x="4" y="4" width="16" height="16" rx="2" />
            <path d="M8 9h8M8 13h8M8 17h4" />
          </>,
        )}
      </button>
    </div>
  );
}

const METER_BARS = 14;

/**
 * How loud the microphone is. It listens to the engine itself, so the
 * readings (ten a second) redraw this and nothing else.
 */
function LevelMeter(props: { active: boolean }) {
  const [level, setLevel] = useState(0);
  useEffect(() => {
    if (!props.active) return setLevel(0);
    const off = api.onEngine((e) => {
      // Speech sits low on the scale, so the square root spreads it out.
      if (e.type === 'dictation_level') setLevel(Math.min(1, Math.sqrt(e.level * 6)));
    });
    return () => {
      off.then((stop) => stop());
    };
  }, [props.active]);
  const lit = Math.round(level * METER_BARS);
  return (
    <span className="mic-meter" role="img" aria-label={props.active ? `Nível do microfone: ${Math.round(level * 100)}%` : 'Microfone desligado'}>
      {Array.from({ length: METER_BARS }, (_, i) => (
        <i key={i} className={i < lit ? 'is-on' : undefined} />
      ))}
    </span>
  );
}

function elapsed(ms: number): string {
  const s = Math.max(0, Math.floor(ms / 1000));
  return `${Math.floor(s / 60)}:${String(s % 60).padStart(2, '0')}`;
}

/** How long a stored dictation took, to the second when it was short. */
function lasted(m: Meeting): string | null {
  if (!m.ended_ms) return null;
  const s = Math.max(1, Math.round((m.ended_ms - m.started_ms) / 1000));
  return s < 60 ? `${s} s` : `${Math.round(s / 60)} min`;
}

/** The clipboard API wants a secure context, which the window may not count as. */
export async function copyText(text: string): Promise<void> {
  try {
    await navigator.clipboard.writeText(text);
    return;
  } catch {
    // Falls through to the old way.
  }
  const box = document.createElement('textarea');
  box.value = text;
  box.style.position = 'fixed';
  box.style.opacity = '0';
  document.body.appendChild(box);
  box.select();
  const done = document.execCommand('copy');
  box.remove();
  if (!done) throw new Error('Não foi possível copiar o texto.');
}

export function DictationView(props: {
  status: Status;
  settings: Settings;
  /** What was said in the latest dictation, which stays on screen after it ends. */
  segments: Segment[];
  /** When the microphone opened; null while it is closed. */
  since: number | null;
  /** The dictations already stored, newest first. */
  previous: Meeting[];
  name: (m: Meeting) => string;
  layout: DictationLayout;
  onLayout: (layout: DictationLayout) => void;
  /** Leaves the text of the dictation just made, back to the list of the others. */
  onShowPast: () => void;
  /** The button that shows the sidebar in a narrow window. */
  menuButton: ReactNode;
  onOpen: (id: string) => void;
  onError: (e: unknown) => void;
}) {
  const { status, settings, segments } = props;
  const on = status.dictating;
  const [starting, setStarting] = useState(false);
  const [copied, setCopied] = useState(false);
  const [now, setNow] = useState(() => Date.now());

  // The click was answered: the microphone opened, or it said why not.
  useEffect(() => setStarting(false), [on, status.dictation_error]);

  useEffect(() => {
    if (!on) return;
    setNow(Date.now());
    const timer = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(timer);
  }, [on]);

  useEffect(() => {
    if (!copied) return;
    const timer = setTimeout(() => setCopied(false), 2000);
    return () => clearTimeout(timer);
  }, [copied]);

  const captionsOnly = settings.mode === 'captions';
  const loading = on && (status.stage === 'loading_model' || !status.device);
  const blocked = captionsOnly
    ? 'O ditado precisa do modelo local. Ative-o nas Configurações.'
    : status.stage === 'error'
      ? 'O modelo não carregou. Veja o motivo na barra lateral.'
      : status.stage !== 'ready' && status.stage !== 'loading_model'
        ? 'O modelo ainda não está pronto.'
        : status.switching
          ? 'O modelo está sendo trocado.'
          : null;

  const toggle = () => {
    if (on) {
      api.dictationStop().catch(props.onError);
    } else {
      setStarting(true);
      api.dictationStart().catch((e) => {
        setStarting(false);
        props.onError(e);
      });
    }
  };

  const copy = () => copyText(segments.map((s) => s.text.trim()).join('\n')).then(() => setCopied(true), props.onError);

  const microphone = settings.microphone ?? `padrão do ${SYSTEM}`;
  const waiting = on && !loading && segments.length === 0;
  // With a dictation of the moment to show, the others stay out of the way; without one, they are the screen.
  const inSession = on || starting || segments.length > 0;

  return (
    <>
      <div className="topbar">{props.menuButton}</div>
      <div className="meeting-view dictation">
        <div className="m-head">
          <div className="m-title">
            <h1>Ditado</h1>
            <div className="meta">
              {on && <span className="live-badge">Gravando</span>}
              <span>Microfone: {microphone}</span>
            </div>
          </div>
          {inSession && (
            <div className="m-actions">
              <LayoutToggle value={props.layout} onChange={props.onLayout} />
              <button className="button" disabled={segments.length === 0} onClick={copy}>
                {copied ? 'Copiado' : 'Copiar tudo'}
              </button>
              {!on && segments.length > 0 && (
                <button className="button" onClick={props.onShowPast}>
                  Ditados anteriores
                </button>
              )}
            </div>
          )}
        </div>

        <section className="dictation-panel">
          <button
            className={`record${on ? ' is-on' : ''}`}
            aria-label={on ? 'Parar o ditado' : 'Começar um novo ditado'}
            title={on ? 'Parar o ditado' : 'Começar um novo ditado'}
            disabled={starting || (!on && blocked !== null)}
            onClick={toggle}
          >
            {on ? (
              <svg aria-hidden="true" width="26" height="26" viewBox="0 0 24 24" fill="currentColor">
                <rect x="6" y="6" width="12" height="12" rx="2.5" />
              </svg>
            ) : (
              <MicIcon size={28} />
            )}
          </button>
          <div className="dictation-state">
            <strong>{on ? (loading ? 'Carregando o modelo…' : 'Ouvindo') : starting ? 'Abrindo o microfone…' : 'Novo ditado'}</strong>
            <span>
              {on
                ? loading
                  ? 'Pode falar: o que você disser espera o modelo e é transcrito em seguida.'
                  : 'Fale normalmente. Cada pausa fecha um trecho.'
                : 'Clique no botão e comece a falar. O texto aparece aqui e fica salvo.'}
            </span>
          </div>
          <div className="dictation-meter">
            <LevelMeter active={on} />
            <span className="elapsed">{on && props.since ? elapsed(now - props.since) : '0:00'}</span>
          </div>
        </section>

        {!on && blocked && (
          <p className="dictation-note" role="status">
            {blocked}
          </p>
        )}
        {status.dictation_error && (
          <div className="alert" role="alert">
            <div className="alert-body">
              <strong>O ditado parou</strong>
              <p>{status.dictation_error}</p>
              {segments.length > 0 && <p>O que foi dito antes está salvo.</p>}
            </div>
          </div>
        )}

        <div className="transcript-scroll">
          {inSession ? (
            <div className="transcript">
              {props.layout === 'separate'
                ? segments.map((s) => (
                    <article key={s.id} className="turn">
                      <div className="turn-body">
                        <div className="turn-head">
                          <span className="turn-time">{wallClock(s.start_ms)}</span>
                        </div>
                        <p className="turn-text">{s.text}</p>
                      </div>
                    </article>
                  ))
                : segments.length > 0 && (
                    <article className="turn">
                      <div className="turn-body">
                        <div className="turn-head">
                          <span className="turn-time">{wallClock(segments[0].start_ms)}</span>
                        </div>
                        <p className="turn-text">{segments.map((s) => s.text.trim()).join(' ')}</p>
                      </div>
                    </article>
                  )}
              {waiting && <p className="hint">O texto aparece aqui assim que você falar.</p>}
              {on && !loading && segments.length > 0 && <div className="listening">Ouvindo…</div>}
            </div>
          ) : (
            <section className="dictation-past" aria-label="Ditados anteriores">
              <h3>Ditados anteriores</h3>
              {props.previous.length === 0 && <p className="hint">Nenhum ditado salvo ainda. Clique no botão acima para fazer o primeiro.</p>}
              {props.previous.map((m) => (
                <button key={m.id} className="past" onClick={() => props.onOpen(m.id)}>
                  <span className="past-name">{props.name(m)}</span>
                  <span className="past-meta">{[lasted(m), `${m.segments} ${m.segments === 1 ? 'trecho' : 'trechos'}`].filter(Boolean).join(' · ')}</span>
                </button>
              ))}
            </section>
          )}
        </div>
      </div>
    </>
  );
}
