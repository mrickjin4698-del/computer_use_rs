import { spawn } from "node:child_process";
import { createInterface } from "node:readline";
import type { ConnectOptions, Fields, Progress } from "./types.js";

export class ComputerError extends Error {
  constructor(message: string, readonly outcome_unknown: boolean) {
    super(message);
    this.name = new.target.name;
  }
}

export class TransportError extends ComputerError {}

export class ToolError extends ComputerError {
  readonly code: string;
  readonly #data: Fields;
  readonly action_index?: number;
  readonly retryable: boolean;

  get data() { return this.#data; }
  get actions(): Progress[] { return Array.isArray(this.#data.actions) ? this.#data.actions : []; }

  constructor(data: Fields) {
    const failure = object(data.error) ? data.error : data;
    const actions: Progress[] = Array.isArray(data.actions) ? data.actions : [];
    const unknown = failure.outcome_unknown === true || data.final_outcome === "outcome_unknown"
      || actions.some(a => a.outcome === "outcome_unknown");
    const code = String(failure.code ?? data.final_outcome ?? "TOOL_ERROR");
    // Keep desktop content out of stacks and enumerable exception properties.
    super("Alice Computer tool failed (" + code + ")", unknown);
    this.code = code;
    this.#data = data;
    if (typeof failure.action_index === "number") this.action_index = failure.action_index;
    this.retryable = !unknown && !actions.length && failure.retryable === true;
  }
}

export function object(value: unknown): value is Fields {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

/** The adapter processes one line at a time. Never pipeline input past a lost reply. */
export class Stdio {
  readonly #child;
  readonly #timeout: number;
  readonly #closed: Promise<void>;
  #stopped = false;
  #tail = Promise.resolve();
  #id = 0;
  #reply?: { resolve: (line: string) => void; reject: (error: Error) => void };

  constructor({ mcpPath = "alice-computer-mcp", mcpArgs = [], sidecarPath, timeoutMs = 45_000 }: ConnectOptions) {
    if (!Number.isInteger(timeoutMs) || timeoutMs < 1 || timeoutMs > 2_147_483_647) {
      throw new RangeError("Invalid timeoutMs");
    }
    this.#timeout = timeoutMs;
    const args = [...mcpArgs];
    if (sidecarPath !== undefined) args.push("--sidecar", sidecarPath);
    const child = this.#child = spawn(mcpPath, args, { stdio: ["pipe", "pipe", "ignore"], windowsHide: true });
    this.#closed = new Promise(resolve => child.once("close", () => resolve()));
    const fail = (error: Error) => this.#stop(error);
    child.on("error", fail);
    child.stdin.on("error", fail);
    const lines = createInterface({ input: child.stdout, crlfDelay: Infinity });
    lines.on("error", fail);
    lines.on("close", () => fail(new Error("MCP stdout closed")));
    lines.on("line", line => {
      if (!this.#reply) return fail(new Error("Unexpected MCP reply"));
      this.#reply.resolve(line);
      this.#reply = undefined;
    });
  }

  #stop(reason: Error) {
    if (this.#stopped) return;
    this.#stopped = true;
    this.#reply?.reject(reason);
    this.#reply = undefined;
    // EOF lets Rust shut down its sidecar. Bound cleanup for a stuck child.
    this.#child.stdin.end();
    const timer = setTimeout(() => this.#child.kill("SIGKILL"), 1000);
    this.#closed.then(() => clearTimeout(timer));
  }

  close() {
    this.#stop(new Error("MCP client closed"));
    return this.#closed;
  }

  initialized() {
    this.#child.stdin.write('{"jsonrpc":"2.0","method":"notifications/initialized"}\n');
  }

  async request<T>(method: string, params: object, decode: (result: Fields) => T, mayAct = false): Promise<T> {
    const id = ++this.#id;
    // Snapshot caller-owned arguments before they can be changed while queued.
    const line = JSON.stringify({ jsonrpc: "2.0", id, method, params }) + "\n";
    const task = this.#tail.then(async () => {
      if (this.#stopped) throw new TransportError("MCP client closed", false);
      const timer = setTimeout(() => this.#stop(new Error(method + " timed out")), this.#timeout);
      try {
        const reply = await new Promise<string>((resolve, reject) => {
          this.#reply = { resolve, reject };
          this.#child.stdin.write(line);
        });
        const message = JSON.parse(reply);
        if (message?.jsonrpc !== "2.0" || message.id !== id) throw new Error("Invalid MCP response ID or version");
        if (object(message.error)) throw new ToolError(message.error.structuredContent ?? message.error);
        if (!object(message.result)) throw new Error("Missing MCP result");
        return decode(message.result);
      } catch (error) {
        if (error instanceof ToolError) throw error;
        const message = error instanceof Error && !(error instanceof SyntaxError) ? error.message : "Invalid MCP response";
        const failure = new TransportError(message, mayAct);
        this.#stop(failure);
        throw failure;
      } finally {
        clearTimeout(timer);
      }
    });
    this.#tail = task.then(() => {}, () => {});
    return task;
  }
}
