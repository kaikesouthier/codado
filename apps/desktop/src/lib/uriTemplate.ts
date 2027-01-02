/**
 * URI templates (RFC 6570) of MCP resources: the variables to ask for, and the address with their
 * values. Values are single texts (no lists or maps); an empty one leaves its part out.
 */
export interface TemplateVariable {
  name: string;
  /** Parts such as `{?page}` may stay empty. */
  required: boolean;
}

interface Operator {
  first: string;
  sep: string;
  /** `name=value` pairs. */
  named: boolean;
  /** Reserved characters (`/`, `:` …) stay as they are. */
  raw: boolean;
}

const OPERATORS: Record<string, Operator> = {
  '': { first: '', sep: ',', named: false, raw: false },
  '+': { first: '', sep: ',', named: false, raw: true },
  '#': { first: '#', sep: ',', named: false, raw: true },
  '.': { first: '.', sep: '.', named: false, raw: false },
  '/': { first: '/', sep: '/', named: false, raw: false },
  ';': { first: ';', sep: ';', named: true, raw: false },
  '?': { first: '?', sep: '&', named: true, raw: false },
  '&': { first: '&', sep: '&', named: true, raw: false },
};

const EXPRESSION = /\{([+#./;?&]?)([^{}]+)\}/g;

/** `name`, `name*` and `name:3`. */
function parts(list: string): Array<{ name: string; max: number | null }> {
  return list.split(',').map((v) => {
    const m = /^(.*?)(?::(\d+)|\*)?$/.exec(v.trim())!;
    return { name: m[1]!, max: m[2] ? Number(m[2]) : null };
  });
}

export function templateVariables(template: string): TemplateVariable[] {
  const out: TemplateVariable[] = [];
  for (const [, op, list] of template.matchAll(EXPRESSION)) {
    const required = op !== '?' && op !== '&' && op !== '#';
    for (const { name } of parts(list!)) {
      const had = out.find((v) => v.name === name);
      if (had) had.required ||= required;
      else out.push({ name, required });
    }
  }
  return out;
}

const strict = (s: string) => encodeURIComponent(s).replace(/[!'()*]/g, (c) => `%${c.charCodeAt(0).toString(16).toUpperCase()}`);
/** Keeps reserved characters and what is percent-encoded already. */
const loose = (s: string) => encodeURI(s).replace(/%25([0-9a-f]{2})/gi, '%$1').replace(/%5B/g, '[').replace(/%5D/g, ']');

export function expandTemplate(template: string, values: Readonly<Record<string, string>>): string {
  return template.replace(EXPRESSION, (_, op: string, list: string) => {
    const o = OPERATORS[op]!;
    const filled = parts(list).flatMap(({ name, max }) => {
      const value = Object.hasOwn(values, name) ? values[name]! : '';
      if (!value) return [];
      const text = (o.raw ? loose : strict)(max === null ? value : [...value].slice(0, max).join(''));
      return [o.named ? `${name}=${text}` : text];
    });
    return filled.length ? o.first + filled.join(o.sep) : '';
  });
}
