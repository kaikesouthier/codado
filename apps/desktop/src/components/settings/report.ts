/**
 * "Report a problem": the public bug form on GitHub, filled in. codado sends nothing itself: the
 * person sees every field first, can change it, and submits the form in their own browser.
 */
export const REPORT_FORM = 'https://github.com/kaikesouthier/codado/issues/new';

export interface ReportFields {
  what: string;
  version: string;
  os: string;
  model: string;
}

/** Windows opens addresses up to 2081 characters. */
const MOST_URL_CHARS = 2_000;

/** Goes into the form when the text does not fit in its address. */
export const PASTE_HERE = 'Paste here: codado copied your text.';

const RULES: Array<[RegExp, string]> = [
  [/(\w+:\/\/)[^\s/@]+@/g, '$1[redacted]@'],
  [/\bBearer\s+[\w.~+/=-]{8,}/gi, 'Bearer [redacted]'],
  [/\bBasic\s+(?=\S*[\d=])[\w.~+/=-]{8,}/gi, 'Basic [redacted]'],
  // NAME_KEY=…, "password": "…", ?token=…
  [/([\w-]*(?:key|token|secret|password|passwd|pwd)["']?\s*[:=]\s*)(?!Bearer |Basic )("[^"\n]*"|'[^'\n]*'|[^\s,;&"']+)/gi, '$1[redacted]'],
  [/\b(?:(?:sk|pk|rk)[-_]|gh[opsu]_|github_pat_|glpat-|xox[abeprs]-|AIza|AKIA|BSA|tvly-|gsk_|hf_|eyJ)[\w.-]{10,}/g, '[redacted]'],
  // Long mixed text, with what follows after a dot (Z.ai keys are `id.secret`).
  [/\b(?=[\w-]*\d)(?=[\w-]*[A-Za-z])[\w-]{32,}(?:\.[\w-]{8,})*/g, '[redacted]'],
  [/[\w.+-]+@[\w-]+(?:\.[\w-]+)*/g, '[email]'],
  // The account's folder; a name with spaces reaches up to the next separator.
  [/((?:[A-Z]:|\/[a-z])[\\/]+Users[\\/]+|\/(?:home|Users)\/)(?:[^\\/:*?"<>|\r\n]+(?=[\\/])|[^\\/\s"']+)/gi, '$1[user]'],
  [/([A-Z]--Users-)[^-\s]+/gi, '$1[user]'],
];

/** Text without keys, tokens, email addresses and the account's name. */
export function redact(text: string, userName?: string | null): string {
  let t = RULES.reduce((s, [what, by]) => s.replace(what, by), text);
  const name = userName?.trim();
  if (name && name.length > 2) t = t.replace(new RegExp(`(?<![\\w[])${name.replace(/[.*+?^${}()|[\]\\]/g, '\\$&')}(?![\\w\\]])`, 'gi'), '[user]');
  return t;
}

/** The form's address with its fields filled in (ids from .github/ISSUE_TEMPLATE/bug_report.yml). `fits` is false when the text has to be pasted. */
export function reportUrl(f: ReportFields): { url: string; fits: boolean } {
  const build = (what: string) => {
    const u = new URL(REPORT_FORM);
    u.searchParams.set('template', 'bug_report.yml');
    for (const [k, v] of Object.entries({ what, version: f.version.slice(0, 120), os: f.os.slice(0, 80), model: f.model.slice(0, 80) })) if (v.trim()) u.searchParams.set(k, v.trim());
    return u.toString();
  };
  const url = build(f.what);
  return url.length <= MOST_URL_CHARS ? { url, fits: true } : { url: build(PASTE_HERE), fits: false };
}
