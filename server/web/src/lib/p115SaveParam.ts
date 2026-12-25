import type { P115SaveSource } from '@/lib/api';

export const MAKER_KIND_HINTS = [
  'japan_censored',
  'japan_uncensored',
  'japan_amateur',
  'fc2',
  'china',
  'western',
] as const;

const SAVE_SOURCES = new Set<string>(['search', 'movie', 'tv', 'maker']);
const MAKER_KINDS = new Set<string>(MAKER_KIND_HINTS);

export function parseSaveSourceParam(raw?: string | null): P115SaveSource {
  const value = (raw || '').trim();
  return SAVE_SOURCES.has(value) ? (value as P115SaveSource) : 'search';
}

export function parseMakerKindParam(raw?: string | null): string | undefined {
  const value = (raw || '').trim();
  return MAKER_KINDS.has(value) ? value : undefined;
}

export function writeSaveParams(
  params: URLSearchParams,
  source?: P115SaveSource | null,
  kindHint?: string | null,
): void {
  const saveSource = parseSaveSourceParam(source);
  if (saveSource === 'search') params.delete('saveSrc');
  else params.set('saveSrc', saveSource);

  const mk = parseMakerKindParam(kindHint);
  if (mk) params.set('mk', mk);
  else params.delete('mk');
}
