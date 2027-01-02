import { Link2, Loader2, Plug, X } from 'lucide-react';
import { useEffect, useId, useRef, useState, type KeyboardEvent, type ReactNode } from 'react';
import { completeMcpArgument, visibleText, type McpWhere } from '@/lib/mcp';
import { own } from '@/lib/own';
import type { McpPromptInfo, McpTemplateInfo } from '@/lib/protocol/types';
import { templateVariables } from '@/lib/uriTemplate';
import { Button, cx } from '../common';

/** The form above a composer: a server's prompt, or a resource template, and what was filled in. */
export type McpFormState = ({ kind: 'prompt'; prompt: McpPromptInfo } | { kind: 'template'; template: McpTemplateInfo }) & {
  /** One opening of a form: an answer that comes after it was closed is for nobody. */
  id: number;
  values: Record<string, string>;
};

let opened = 0;
export const nextFormId = () => ++opened;

/** uiState key of a composer's form: it stays when the person looks at another session. */
export const mcpFormKey = (composerKey: string) => `mcp-form:${composerKey}`;

export interface McpFormProps {
  state: McpFormState;
  where: McpWhere;
  onChange(values: Record<string, string>): void;
  onClose(): void;
  /** Rejects when it failed: the form stays, with the reason. */
  onSend(values: Record<string, string>): Promise<void>;
  /** Prompts only: the text goes into the message box instead. */
  onEdit(values: Record<string, string>): Promise<void>;
}

interface Field {
  name: string;
  title: string | null;
  description: string;
  required: boolean;
}

/** Asks for what a server's prompt (or resource address) needs, suggests the server's values, then acts. */
export function McpForm({ state, where, onChange, onClose, onSend, onEdit }: McpFormProps) {
  const source = state.kind === 'prompt' ? state.prompt : state.template;
  const fields: Field[] = state.kind === 'prompt' ? state.prompt.arguments : templateVariables(state.template.uri_template).map((v) => ({ ...v, title: null, description: '' }));
  const { values } = state;
  const [working, setWorking] = useState<'send' | 'edit' | null>(null);
  const [error, setError] = useState<string | null>(null);
  const root = useRef<HTMLElement>(null);
  const filledIn = (name: string) => own(values, name) ?? '';
  const missing = fields.filter((f) => f.required && !filledIn(f.name).trim());

  useEffect(() => {
    // The first field, or the button when there is nothing to fill in: Enter sends.
    root.current?.querySelector<HTMLElement>('textarea, [data-primary]')?.focus();
  }, []);

  const act = (what: 'send' | 'edit') => {
    if (working) return;
    if (missing.length) {
      setError(`Fill in ${missing.map((f) => visibleText(f.title ?? f.name)).join(', ')} first.`);
      return;
    }
    setWorking(what);
    setError(null);
    // Arguments left empty are left out: the server's own defaults apply.
    const filled = Object.fromEntries(fields.flatMap((f) => (filledIn(f.name).trim() ? [[f.name, filledIn(f.name)]] : [])));
    void (what === 'send' ? onSend(filled) : onEdit(filled))
      .catch((e: unknown) => setError(e instanceof Error ? e.message : String(e)))
      .finally(() => setWorking(null));
  };
  const onKeyDown = (e: KeyboardEvent<HTMLElement>) => {
    if (e.key === 'Escape' && !e.defaultPrevented) {
      e.preventDefault();
      e.stopPropagation();
      onClose();
    }
  };
  const label = state.kind === 'prompt' ? `/${source.server}:${source.name}` : (source.title ?? source.name);
  const complete = (argument: string, value: string) =>
    completeMcpArgument(where, source.server, state.kind === 'prompt' ? { prompt: state.prompt.name } : { template: state.template.uri_template }, argument, value, values);
  return (
    <section
      ref={root}
      aria-label={state.kind === 'prompt' ? `Prompt ${visibleText(source.name)}` : `Resource ${visibleText(source.name)}`}
      onKeyDown={onKeyDown}
      className="mb-2 flex max-h-[min(45vh,calc(100vh-470px))] min-h-36 flex-col rounded-2xl border border-border bg-raised shadow-composer"
    >
      <header className="flex h-9 shrink-0 items-center gap-1.5 border-b border-border-subtle px-3 text-xs text-fg-3">
        {state.kind === 'prompt' ? <Plug size={14} strokeWidth={1.75} className="shrink-0 text-accent" aria-hidden /> : <Link2 size={14} strokeWidth={1.75} className="shrink-0 text-accent" aria-hidden />}
        <span className={cx('min-w-0 truncate font-semibold text-fg-2', state.kind === 'prompt' && 'font-mono text-code-sm')}>{visibleText(label)}</span>
        <span className="min-w-0 truncate">{state.kind === 'prompt' ? visibleText(source.title ?? '') : `from ${source.server}`}</span>
        <span className="flex-1" />
        <button type="button" aria-label="Close" title="Close (Esc)" onClick={onClose} className="tx-icon-btn">
          <X size={14} strokeWidth={1.75} aria-hidden />
        </button>
      </header>
      <div className="min-h-0 flex-1 space-y-3 overflow-y-auto px-3 py-2.5">
        {source.description ? <p className="text-sm whitespace-pre-wrap text-fg-2">{visibleText(source.description)}</p> : null}
        {fields.map((f) => (
          <FieldInput
            key={f.name}
            field={f}
            value={filledIn(f.name)}
            invalid={!!error && missing.includes(f)}
            suggest={source.completes ? (v) => complete(f.name, v) : null}
            onChange={(v) => {
              setError(null);
              onChange({ ...values, [f.name]: v });
            }}
            onEnter={() => act('send')}
          />
        ))}
      </div>
      <footer className="flex shrink-0 flex-wrap items-center justify-end gap-1.5 border-t border-border-subtle px-3 py-2">
        <span role={error ? 'alert' : 'status'} className={cx('mr-auto flex min-w-0 flex-1 items-center gap-1.5 text-xs', error ? 'text-danger' : 'text-fg-3')}>
          {error ? (
            visibleText(error)
          ) : working ? (
            <>
              <Loader2 size={12} strokeWidth={1.75} className="shrink-0 animate-spin" aria-hidden />
              Asking {source.server}…
            </>
          ) : null}
        </span>
        {state.kind === 'prompt' ? (
          <Button size="sm" disabled={!!working} title="Put the text into the message box, to change it first" onClick={() => act('edit')}>
            Edit first
          </Button>
        ) : null}
        <Button size="sm" variant="primary" data-primary="" disabled={!!working} onClick={() => act('send')}>
          {state.kind === 'prompt' ? 'Send' : 'Attach'}
        </Button>
      </footer>
    </section>
  );
}

interface FieldInputProps {
  field: Field;
  value: string;
  invalid: boolean;
  suggest: ((value: string) => Promise<string[]>) | null;
  onChange(v: string): void;
  onEnter(): void;
}

const SHOWN = 8;

function FieldInput({ field, value, invalid, suggest, onChange, onEnter }: FieldInputProps): ReactNode {
  const id = useId();
  const [focused, setFocused] = useState(false);
  const [options, setOptions] = useState<string[]>([]);
  const [active, setActive] = useState(-1);
  const ask = useRef(suggest);
  ask.current = suggest;
  useEffect(() => {
    if (!focused || !ask.current) return;
    let live = true;
    const t = setTimeout(() => {
      void ask.current?.(value).then((v) => {
        if (!live) return;
        setOptions(v.filter((o) => o !== value).slice(0, SHOWN));
        setActive(-1);
      });
    }, 150);
    return () => {
      live = false;
      clearTimeout(t);
    };
  }, [focused, value]);
  const shown = focused ? options : [];
  const pick = (o: string) => {
    onChange(o);
    setOptions([]);
    setActive(-1);
  };
  const onKeyDown = (e: KeyboardEvent<HTMLTextAreaElement>) => {
    if (e.nativeEvent.isComposing || e.keyCode === 229) return;
    if (shown.length && !value.includes('\n') && (e.key === 'ArrowDown' || e.key === 'ArrowUp')) {
      e.preventDefault();
      // One stop more than there are values: back in the text, nothing is picked.
      const n = shown.length + 1;
      setActive((a) => ((a + 1 + (e.key === 'ArrowDown' ? 1 : n - 1)) % n) - 1);
      return;
    }
    if (e.key === 'Enter' && !e.shiftKey && !e.altKey) {
      e.preventDefault();
      if (active >= 0 && shown[active] !== undefined) pick(shown[active]);
      else onEnter();
    }
  };
  return (
    <div className="min-w-0">
      <div className="mb-1 flex flex-wrap items-baseline gap-x-2 text-sm">
        <label htmlFor={id} className="font-medium text-fg">
          {visibleText(field.title ?? field.name)}
        </label>
        <span className="text-xs text-fg-3">{field.required ? 'required' : 'optional'}</span>
        {field.description ? (
          <span id={`${id}-d`} className="min-w-0 text-xs text-fg-3">
            {visibleText(field.description)}
          </span>
        ) : null}
      </div>
      <textarea
        id={id}
        rows={1}
        value={value}
        required={field.required}
        aria-invalid={invalid || undefined}
        aria-describedby={field.description ? `${id}-d` : undefined}
        role={suggest ? 'combobox' : undefined}
        aria-autocomplete={suggest ? 'list' : undefined}
        aria-expanded={suggest ? shown.length > 0 : undefined}
        aria-controls={shown.length ? `${id}-l` : undefined}
        aria-activedescendant={active >= 0 ? `${id}-l-${active}` : undefined}
        onChange={(e) => onChange(e.target.value)}
        onFocus={() => setFocused(true)}
        onBlur={() => setFocused(false)}
        onKeyDown={onKeyDown}
        className={cx(
          'block field-sizing-content max-h-32 min-h-8 w-full resize-none rounded-md border bg-sunken px-2.5 py-1.5 text-sm text-fg focus:outline-2 focus:outline-offset-1 focus:outline-focus',
          invalid ? 'border-danger-border' : 'border-border',
        )}
      />
      {shown.length ? (
        <ul id={`${id}-l`} role="listbox" aria-label={`Values for ${visibleText(field.title ?? field.name)}`} className="mt-1 flex flex-wrap gap-1">
          {shown.map((o, i) => (
            <li
              key={o}
              id={`${id}-l-${i}`}
              role="option"
              aria-selected={i === active}
              onMouseDown={(e) => e.preventDefault() /* keep the field focused */}
              onClick={() => pick(o)}
              className={cx(
                'max-w-60 cursor-default truncate rounded-full border px-2.5 py-0.5 text-xs transition-colors',
                i === active ? 'border-accent bg-accent-soft text-fg' : 'border-border text-fg-2 hover:bg-hover hover:text-fg',
              )}
            >
              {o}
            </li>
          ))}
        </ul>
      ) : null}
    </div>
  );
}
