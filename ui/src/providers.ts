// Provider catalog for Settings → Model & Providers.
//
// Source of truth: app/catalog/providers.json (Lane B). It is picked up at
// build time via import.meta.glob, so the UI builds with or without it:
// absent file (or unexpected shape) -> the small built-in fallback below.
// Field names are normalized defensively because the catalog schema is
// owned by another lane; unknown fields are ignored, missing ones default.

export interface Provider {
  id: string;
  name: string;
  vendor: string;
  free: boolean;
  vision: boolean;
  local: boolean;
  defaultModel: string;
  models: string[];
  getKeyUrl: string;
  quotaNote: string;
  privacyNote: string;
  keyEnv: string;
  keyRequired: boolean;
  recommended: boolean;
  group: 'free' | 'trial' | 'paid' | 'local';
  badges: string[]; // extra catalog badges, e.g. "No card", "Account ID required"
}

// Built-in fallback (verified free vision providers per PLAN synthesis;
// Gemini is Badar's chosen default). Used only until the catalog lands.
const FALLBACK: Provider[] = [
  {
    id: 'gemini', name: 'Google Gemini', vendor: 'gemini', free: true, vision: true, local: false,
    defaultModel: 'gemini-3.5-flash-lite', models: ['gemini-3.5-flash-lite'],
    getKeyUrl: 'https://aistudio.google.com/apikey',
    quotaNote: 'Generous free tier for everyday tasks.',
    privacyNote: 'Free-tier requests may be used to improve Google models. Your screen is sent to Google while a task runs.',
    keyEnv: 'GEMINI_API_KEY', keyRequired: true, recommended: true, group: 'free', badges: [],
  },
  {
    id: 'groq', name: 'Groq', vendor: 'groq', free: true, vision: true, local: false,
    defaultModel: 'qwen/qwen3.8-27b', models: ['qwen/qwen3.8-27b'],
    getKeyUrl: 'https://console.groq.com/keys',
    quotaNote: 'Free tier with daily request limits.',
    privacyNote: 'Your screen is sent to Groq while a task runs.',
    keyEnv: 'GROQ_API_KEY', keyRequired: true, recommended: false, group: 'free', badges: [],
  },
  {
    id: 'openrouter', name: 'OpenRouter', vendor: 'openrouter', free: true, vision: true, local: false,
    defaultModel: '', models: [],
    getKeyUrl: 'https://openrouter.ai/keys',
    quotaNote: 'Free models are rate-limited; paid models need credit.',
    privacyNote: 'Requests route through OpenRouter to the model company you pick.',
    keyEnv: 'OPENROUTER_API_KEY', keyRequired: true, recommended: false, group: 'free', badges: [],
  },
  {
    id: 'cloudflare', name: 'Cloudflare Workers AI', vendor: 'cloudflare', free: true, vision: true, local: false,
    defaultModel: '', models: [],
    getKeyUrl: 'https://dash.cloudflare.com/profile/api-tokens',
    quotaNote: 'Free daily allowance on the Workers plan.',
    privacyNote: 'Your screen is sent to Cloudflare while a task runs.',
    keyEnv: 'CLOUDFLARE_API_TOKEN', keyRequired: true, recommended: false, group: 'free', badges: [],
  },
  {
    id: 'sambanova', name: 'SambaNova', vendor: 'sambanova', free: true, vision: true, local: false,
    defaultModel: '', models: [],
    getKeyUrl: 'https://cloud.sambanova.ai/apis',
    quotaNote: 'Free tier with rate limits.',
    privacyNote: 'Your screen is sent to SambaNova while a task runs.',
    keyEnv: 'SAMBANOVA_API_KEY', keyRequired: true, recommended: false, group: 'free', badges: [],
  },
  {
    id: 'ollama', name: 'Ollama (on this PC)', vendor: 'ollama', free: true, vision: true, local: true,
    defaultModel: '', models: [],
    getKeyUrl: '',
    quotaNote: 'Runs locally. No quota, needs a vision model downloaded.',
    privacyNote: 'Nothing leaves this computer.',
    keyEnv: '', keyRequired: false, recommended: false, group: 'local', badges: [],
  },
  {
    id: 'demo', name: 'Demo (offline)', vendor: 'fake', free: true, vision: false, local: true,
    defaultModel: 'demo', models: ['demo'],
    getKeyUrl: '',
    quotaNote: 'Scripted dry-run demo. No key, nothing captured.',
    privacyNote: 'Nothing leaves this computer.',
    keyEnv: '', keyRequired: false, recommended: false, group: 'local', badges: [],
  },
];

type Raw = Record<string, unknown>;

function str(r: Raw, ...keys: string[]): string {
  for (const k of keys) {
    const v = r[k];
    if (typeof v === 'string' && v) return v;
  }
  return '';
}

function bool(r: Raw, ...keys: string[]): boolean {
  for (const k of keys) if (typeof r[k] === 'boolean') return r[k] as boolean;
  return false;
}

function normalize(raw: unknown): Provider[] {
  const list: unknown[] = Array.isArray(raw)
    ? raw
    : Array.isArray((raw as Raw)?.providers)
      ? ((raw as Raw).providers as unknown[])
      : [];
  const out: Provider[] = [];
  for (const item of list) {
    if (!item || typeof item !== 'object') continue;
    const r = item as Raw;
    const id = str(r, 'id', 'vendor', 'slug') || str(r, 'name').toLowerCase().replace(/\s+/g, '-');
    if (!id) continue;
    const modelsRaw = Array.isArray(r.models) ? r.models : [];
    const models = modelsRaw
      .map((m) => (typeof m === 'string' ? m : str(m as Raw, 'id', 'name')))
      .filter(Boolean);
    const freeTier = r.freeTier ?? r.free_tier;
    const badges = Array.isArray(r.badges) ? r.badges.filter((b): b is string => typeof b === 'string') : [];
    const freeStatus = str(r, 'freeStatus', 'free_status');
    const group = str(r, 'group');
    const groupNorm: Provider['group'] =
      group === 'trial' || group === 'paid' || group === 'local' ? group : 'free';
    const modelVision = modelsRaw.some(
      (m) => m !== null && typeof m === 'object' && (m as Raw).vision === true,
    );
    out.push({
      id,
      name: str(r, 'name', 'label') || id,
      vendor: str(r, 'vendor') || id,
      free: bool(r, 'free', 'isFree') || Boolean(freeTier) || badges.includes('Free')
        || freeStatus.startsWith('free') || freeStatus.startsWith('keyless') || freeStatus === 'local',
      vision: bool(r, 'vision', 'visionCapable', 'supportsVision') || badges.includes('Vision') || modelVision,
      local: bool(r, 'local', 'isLocal') || group === 'local' || badges.includes('Local'),
      defaultModel: str(r, 'defaultModel', 'default_model', 'model') || models[0] || '',
      models,
      getKeyUrl: str(r, 'getKeyUrl', 'get_key_url', 'keyUrl', 'signupUrl', 'apiKeyUrl'),
      quotaNote: str(r, 'quotaNote', 'quota', 'quota_note', 'limits') ||
        (typeof freeTier === 'string' ? freeTier : ''),
      privacyNote: str(r, 'privacyNote', 'privacy', 'privacy_note', 'notes'),
      keyEnv: str(r, 'keyEnv', 'key_env', 'envVar', 'apiKeyEnv', 'keyEnvVar'),
      keyRequired: typeof r.keyRequired === 'boolean' ? r.keyRequired : group !== 'local',
      recommended: bool(r, 'recommended', 'isDefault', 'default') || badges.includes('Recommended') || id === 'gemini',
      group: groupNorm,
      badges,
    });
  }
  return out;
}

// ../../catalog/providers.json relative to ui/src (app/catalog/providers.json).
const catalogModules = import.meta.glob('../../catalog/providers.json', { eager: true }) as Record<
  string,
  { default: unknown }
>;

function loadCatalog(): { providers: Provider[]; fromCatalog: boolean } {
  for (const mod of Object.values(catalogModules)) {
    const providers = normalize(mod.default);
    if (providers.length > 0) {
      // Gemini stays the highlighted default (Badar's decision) even if the
      // catalog marks another provider recommended.
      for (const p of providers) p.recommended = p.id === 'gemini' || p.vendor === 'gemini';
      if (!providers.some((p) => p.recommended) && providers[0]) providers[0].recommended = true;
      return { providers, fromCatalog: true };
    }
  }
  return { providers: FALLBACK, fromCatalog: false };
}

const loaded = loadCatalog();
export const PROVIDERS: Provider[] = loaded.providers;
export const CATALOG_FROM_FILE: boolean = loaded.fromCatalog;
