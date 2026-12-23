/**
 * MCP 服务工具指南（设置页「MCP 服务 / 工具 Skill 指南」）
 */
import { apiFetch, parseError } from './client';
import type { Envelope } from './client';

export interface McpToolParam {
  name: string;
  type: string;
  required: boolean;
  default?: unknown;
  enum: string[];
}

export interface McpToolGuide {
  name: string;
  category: string;
  description: string;
  params: McpToolParam[];
  skill: string;
  example: string;
}

export async function getMcpGuide(): Promise<McpToolGuide[]> {
  const res = await apiFetch('/mcp/guide');
  if (!res.ok) throw new Error(await parseError(res));
  const data = ((await res.json()) as Envelope<{ tools: McpToolGuide[] }>).data;
  return data?.tools ?? [];
}
