/**
 * 自定义 SVG 图标白名单清理。
 * 只保留受限 SVG 图形标签与安全属性，丢弃脚本、事件属性、外链与文本内容。
 */

const ALLOWED_TAGS = new Set([
  'svg',
  'g',
  'path',
  'circle',
  'rect',
  'line',
  'polyline',
  'polygon',
  'ellipse',
  'defs',
  'lineargradient',
  'radialgradient',
  'stop',
  'clippath',
  'mask',
  'use',
  'symbol',
]);

const ALLOWED_ATTRS = new Set([
  'xmlns',
  'xmlns:xlink',
  'xml:space',
  'viewbox',
  'width',
  'height',
  'fill',
  'fill-rule',
  'fill-opacity',
  'stroke',
  'stroke-width',
  'stroke-linecap',
  'stroke-linejoin',
  'stroke-miterlimit',
  'stroke-dasharray',
  'stroke-dashoffset',
  'stroke-opacity',
  'opacity',
  'color',
  'class',
  'id',
  'x',
  'y',
  'x1',
  'y1',
  'x2',
  'y2',
  'cx',
  'cy',
  'r',
  'rx',
  'ry',
  'd',
  'points',
  'transform',
  'offset',
  'stop-color',
  'stop-opacity',
  'gradientunits',
  'gradienttransform',
  'spreadmethod',
  'clip-path',
  'clip-rule',
  'mask',
  'preserveaspectratio',
  'focusable',
  'role',
  'aria-hidden',
  'aria-label',
  'vector-effect',
  'shape-rendering',
  'text-anchor',
  'dominant-baseline',
  'dx',
  'dy',
  'rotate',
  'href',
  'xlink:href',
]);

const ATTR_CASE: Record<string, string> = {
  viewbox: 'viewBox',
  gradientunits: 'gradientUnits',
  gradienttransform: 'gradientTransform',
  spreadmethod: 'spreadMethod',
  preserveaspectratio: 'preserveAspectRatio',
  lineargradient: 'linearGradient',
  radialgradient: 'radialGradient',
  clippath: 'clipPath',
};

function escapeAttr(value: string): string {
  return value
    .replace(/&/g, '&amp;')
    .replace(/"/g, '&quot;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;');
}

function cleanAttrValue(raw: string): string | null {
  const v = raw.trim();
  if (!v) return '';
  if (/[\u0000-\u001f]/.test(v)) return null;
  const compact = v.replace(/\s+/g, '').toLowerCase();
  if (
    compact.startsWith('javascript:') ||
    compact.startsWith('vbscript:') ||
    compact.startsWith('data:')
  ) {
    return null;
  }
  if (/url\s*\(/i.test(v)) {
    if (!/^url\(\s*(['"]?)#[A-Za-z0-9_.:-]+\1\s*\)$/i.test(v)) return null;
  }
  return v;
}

function parseAttrs(input: string): string {
  const out: string[] = [];
  let i = 0;
  while (i < input.length) {
    while (i < input.length && /[\s/]/.test(input[i])) i++;
    if (i >= input.length) break;
    const nameStart = i;
    while (i < input.length && !/[\s=/>]/.test(input[i])) i++;
    const rawName = input.slice(nameStart, i);
    if (!rawName) {
      i++;
      continue;
    }
    while (i < input.length && /\s/.test(input[i])) i++;
    let value = '';
    if (input[i] === '=') {
      i++;
      while (i < input.length && /\s/.test(input[i])) i++;
      if (input[i] === '"' || input[i] === "'") {
        const quote = input[i++];
        const valueStart = i;
        while (i < input.length && input[i] !== quote) i++;
        value = input.slice(valueStart, i);
        if (i < input.length) i++;
      } else {
        const valueStart = i;
        while (i < input.length && !/[\s>]/.test(input[i])) i++;
        value = input.slice(valueStart, i);
      }
    }
    const lower = rawName.toLowerCase();
    if (!ALLOWED_ATTRS.has(lower)) continue;
    if (lower === 'href' || lower === 'xlink:href') {
      if (!/^#[A-Za-z0-9_.:-]+$/.test(value.trim())) continue;
    }
    const cleaned = cleanAttrValue(value);
    if (cleaned === null) continue;
    const name = ATTR_CASE[lower] || rawName;
    out.push(`${name}="${escapeAttr(cleaned)}"`);
  }
  return out.join(' ');
}

export function sanitizeSvgIcon(raw: string): string {
  if (!raw) return '';
  let out = '';
  let i = 0;
  let skipTag: string | null = null;

  while (i < raw.length) {
    const lt = raw.indexOf('<', i);
    if (lt < 0) break;

    if (skipTag) {
      const closeRe = new RegExp(`</\\s*${skipTag}\\s*>`, 'i');
      const rest = raw.slice(lt);
      const match = closeRe.exec(rest);
      if (!match) break;
      i = lt + match.index + match[0].length;
      skipTag = null;
      continue;
    }

    if (raw.startsWith('<!--', lt)) {
      const end = raw.indexOf('-->', lt + 4);
      i = end < 0 ? raw.length : end + 3;
      continue;
    }
    if (raw.startsWith('<![CDATA[', lt)) {
      const end = raw.indexOf(']]>', lt + 9);
      i = end < 0 ? raw.length : end + 3;
      continue;
    }
    if (raw[lt + 1] === '!' || raw[lt + 1] === '?') {
      const end = raw.indexOf('>', lt + 2);
      i = end < 0 ? raw.length : end + 1;
      continue;
    }

    let j = lt + 1;
    let closing = false;
    if (raw[j] === '/') {
      closing = true;
      j++;
    }
    while (j < raw.length && /\s/.test(raw[j])) j++;
    const nameStart = j;
    while (j < raw.length && /[A-Za-z0-9:_-]/.test(raw[j])) j++;
    const rawTag = raw.slice(nameStart, j);
    const tag = rawTag.toLowerCase();
    if (!tag) {
      i = lt + 1;
      continue;
    }

    let k = j;
    let quote: string | null = null;
    while (k < raw.length) {
      const ch = raw[k];
      if (quote) {
        if (ch === quote) quote = null;
      } else if (ch === '"' || ch === "'") {
        quote = ch;
      } else if (ch === '>') {
        break;
      }
      k++;
    }
    if (k >= raw.length) break;

    let inner = raw.slice(j, k);
    i = k + 1;

    if (closing) {
      if (ALLOWED_TAGS.has(tag)) {
        out += `</${ATTR_CASE[tag] || tag}>`;
      }
      continue;
    }

    let selfClosing = false;
    const trimmed = inner.replace(/\s+$/, '');
    if (trimmed.endsWith('/')) {
      selfClosing = true;
      inner = trimmed.slice(0, -1);
    }

    if (!ALLOWED_TAGS.has(tag)) {
      if (!selfClosing) skipTag = tag;
      continue;
    }

    const attrs = parseAttrs(inner);
    const outTag = ATTR_CASE[tag] || tag;
    out += `<${outTag}${attrs ? ` ${attrs}` : ''}${selfClosing ? ' /' : ''}>`;
  }

  return out;
}
