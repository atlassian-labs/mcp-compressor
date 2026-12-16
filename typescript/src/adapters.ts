/**
 * Per-call details the local tool bridge passes to a host tool handler.
 *
 * `callContext` is the value of the `X-MCP-Compressor-Call-Context` request
 * header, which generated clients send when `MCP_COMPRESSOR_CALL_CONTEXT` is
 * set; it is `undefined` otherwise. `signal` aborts when the bridge client
 * disconnects before the handler finishes.
 */
export interface ExecutableToolCall {
  callContext?: string;
  signal: AbortSignal;
}

export interface ExecutableTool<TResult = string> {
  name: string;
  title?: string | null;
  annotations?: Record<string, unknown> | null;
  description?: string;
  inputSchema: Record<string, unknown>;
  execute(input?: Record<string, unknown>, call?: ExecutableToolCall): Promise<TResult>;
}

export interface AISDKToolFactory<TTool = unknown> {
  (options: {
    description?: string;
    inputSchema: Record<string, unknown>;
    execute: (input: Record<string, unknown>) => Promise<string>;
  }): TTool;
}

export function toAISDKTools<TTool = unknown>(
  tools: Record<string, ExecutableTool<string>>,
  options: { tool?: AISDKToolFactory<TTool> } = {},
): Record<string, TTool | Omit<ExecutableTool<string>, "name">> {
  const result: Record<string, TTool | Omit<ExecutableTool<string>, "name">> = {};
  for (const [name, executable] of Object.entries(tools)) {
    const definition = {
      description: executable.description,
      inputSchema: executable.inputSchema,
      execute: (input: Record<string, unknown>) => executable.execute(input),
    };
    result[name] = options.tool ? options.tool(definition) : definition;
  }
  return result;
}

export function toMastraTools(
  tools: Record<string, ExecutableTool<string>>,
): Record<string, Omit<ExecutableTool<string>, "name">> {
  const result: Record<string, Omit<ExecutableTool<string>, "name">> = {};
  for (const [name, executable] of Object.entries(tools)) {
    result[name] = {
      description: executable.description,
      inputSchema: executable.inputSchema,
      execute: (input: Record<string, unknown> = {}) => executable.execute(input),
    };
  }
  return result;
}
