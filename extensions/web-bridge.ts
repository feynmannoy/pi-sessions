import { realpathSync } from "node:fs";
import { createConnection, type Socket } from "node:net";
import { createInterface } from "node:readline";
import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";

type Tool = { id: string; name: string; args: string; progress: string; state: "queued" | "running" | "done" | "failed" | "unfinished" };
type Item = { kind: "user" | "assistant" | "tool"; text: string; tool?: Tool };
type Message = { role: string; content?: unknown; toolCallId?: string; isError?: boolean };
const limit = 40;
const clip = (text: string, size: number) => text.length <= size ? text : `${text.slice(0,size).toWellFormed()}\n…`;

function visibleText(content: unknown, max: number): string {
	if (typeof content === "string") return clip(content,max);
	if (!Array.isArray(content)) return "";
	let text = "";
	for (const block of content) {
		if (block?.type !== "text" || typeof block.text !== "string" || !block.text) continue;
		text += (text ? "\n" : "") + clip(block.text,max);
		if (text.length > max) break;
	}
	return clip(text,max);
}

function argsText(args: unknown): string {
	try { return clip(JSON.stringify(args, null, 2) ?? "",2000); } catch { return ""; }
}

export default function (pi: ExtensionAPI) {
	const path = process.env.PIS_WEB_SOCKET;
	if (!path) return;
	let ctx: ExtensionContext | undefined;
	let items: Item[] = [], partial = "", phase = "idle", busyUntil = 0;
	let timer: ReturnType<typeof setTimeout> | undefined, retry: ReturnType<typeof setTimeout> | undefined;
	let sessionId: string | undefined;
	const append = (item: Item) => { items.push(item); if (items.length > limit) items.shift(); };
	const toolItem = (id: string) => items.findLast(item => item.tool?.id === id);
	function ensureTool(id: string, name: string, args: unknown): Item & {tool: Tool} {
		const found = toolItem(id);
		if (found?.tool) return found as Item & {tool: Tool};
		const item = {kind:"tool" as const,text:"",tool:{id,name:clip(name,80),args:argsText(args),progress:"",state:"queued" as const}};
		append(item);
		return item;
	}
	function record(message: Message) {
		if (message.role === "user" || message.role === "assistant") {
			const text = visibleText(message.content,4000);
			if (text) append({kind:message.role,text});
			if (message.role === "assistant" && Array.isArray(message.content)) {
				for (const block of message.content) {
					if (block?.type === "toolCall" && typeof block.id === "string") ensureTool(block.id,block.name,block.arguments);
				}
			}
		} else if (message.role === "toolResult" && message.toolCallId) {
			const item = toolItem(message.toolCallId);
			if (!item?.tool) return;
			item.text = visibleText(message.content,3000);
			item.tool.state = message.isError || item.tool.state === "failed" ? "failed" : "done";
		}
	}
	function settleTools() {
		for (const {tool} of items) if (tool && (tool.state === "queued" || tool.state === "running")) tool.state = "unfinished";
	}
	function schedule() {
		if (!timer) timer = setTimeout(() => { timer = undefined; publish(); },100);
	}
	let socket: Socket | undefined, connected = false, draining = false, closed = false, updated = 0;
	const write = (frame: object) => { if (connected && socket && !socket.destroyed) socket.write(`${JSON.stringify(frame)}\n`); };
	function publish() {
		if (!ctx || !connected || !socket || draining) return;
		if (socket.writableLength > 256 * 1024) {
			draining = true;
			socket.once("drain", () => { draining = false; publish(); });
			return;
		}
		const running = items.flatMap(({tool}) => tool?.state === "running" ? [tool.name] : []);
		write({type:"state",snapshot:{session:ctx.sessionManager.getSessionId(),title:pi.getSessionName() ?? "未命名会话",
			window:process.env.PIS_WEB_WINDOW,file:ctx.sessionManager.getSessionFile(),updated,directory:ctx.cwd,items,status:running.length ? `tool:${running.join("、")}` : phase,partial}});
	}
	function reconcile(next: ExtensionContext) {
		ctx = next; sessionId = next.sessionManager.getSessionId(); partial = ""; phase = "idle"; busyUntil = 0;
		items = [];
		for (const entry of next.sessionManager.getBranch().slice(-limit * 3)) if (entry.type === "message") record(entry.message);
		settleTools();
		publish();
	}
	function connect() {
		if (closed || !path) return;
		const peer = createConnection(path);
		socket = peer;
		const input = createInterface({ input: peer, crlfDelay: Infinity });
		peer.on("connect", () => { connected = true; publish(); });
		// The server may be off until the user presses Ctrl+K.
		peer.on("error", () => { connected = false; });
		input.on("error", () => {}); // readline also forwards the socket error.
		peer.on("close", () => {
			connected = false; draining = false; input.close();
			if (!closed) { retry = setTimeout(connect,1000); retry.unref(); }
		});
		input.on("line", onCommand);
	}
	function onCommand(line: string) {
		let request;
		try { request = JSON.parse(line); } catch { return; }
		if (!Number.isSafeInteger(request?.request)) return;
		const ack = (error?: string) => write({type:"ack",request:request.request,error});
		if (!ctx || request.session !== ctx.sessionManager.getSessionId()) return ack("终端已切换会话，请重新打开。");
		if (request.type === "rename") {
			if (typeof request.name !== "string" || !request.name.trim() || [...request.name].length > 80 || /[\u0000-\u001f\u007f]/u.test(request.name)) return ack("会话名无效。");
			try { pi.setSessionName(request.name); publish(); ack(); } catch { ack("Pi 没有保存会话名。"); }
			return;
		}
		if (request.type !== "prompt") return ack("不支持此操作。");
		if (request.file !== undefined) {
			const file = ctx.sessionManager.getSessionFile();
			try { if (!file || realpathSync(file) !== request.file) return ack("终端已切换会话，请重新打开。"); }
			catch { return ack("原会话文件不可用。"); }
		}
		if (!ctx.isIdle() || phase !== "idle" || Date.now() < busyUntil) return ack("Pi 正在处理消息，请等本轮结束。");
		if (typeof request.text !== "string" || !request.text.trim() || Buffer.byteLength(request.text) > 8192) return ack("消息无效。");
		try {
			busyUntil = Date.now() + 500;
			pi.sendUserMessage(request.text,{expandPromptTemplates:false});
			if (phase === "idle") phase = "working";
			publish(); ack();
		} catch { busyUntil = 0; ack("Pi 拒绝了这条消息。"); }
	}
	connect();

	pi.on("session_start", (_event,next) => reconcile(next));
	pi.on("session_tree", (_event,next) => reconcile(next));
	pi.on("session_info_changed", () => publish());
	pi.on("session_shutdown", () => { closed = true; clearTimeout(retry); clearTimeout(timer); socket?.destroy(); });
	pi.on("agent_start", () => { updated = Date.now(); phase = "working"; publish(); });
	pi.on("agent_settled", (_event,next) => {
		if (sessionId !== next.sessionManager.getSessionId()) { reconcile(next); return; }
		ctx = next; partial = ""; phase = "idle"; busyUntil = 0; settleTools(); publish();
	});
	pi.on("message_update", ({message,assistantMessageEvent}) => {
		const type = assistantMessageEvent.type;
		if (type.startsWith("thinking_")) phase = "thinking"; // Do not forward private thinking text.
		if (type.startsWith("text_")) { phase = "replying"; partial = visibleText(message.content,4000); }
		schedule();
	});
	pi.on("message_end", ({message}) => {
		record(message); updated = Date.now();
		if (message.role === "assistant") { partial = ""; phase = "working"; }
		publish();
	});
	pi.on("tool_execution_start", event => {
		const {tool} = ensureTool(event.toolCallId,event.toolName,event.args);
		tool.args = argsText(event.args); tool.state = "running"; publish();
	});
	pi.on("tool_execution_update", event => {
		const item = toolItem(event.toolCallId);
		if (item?.tool?.state !== "running") return;
		item.tool.progress = visibleText(event.partialResult?.content,2000); schedule();
	});
	pi.on("tool_execution_end", event => {
		const item = toolItem(event.toolCallId);
		if (!item?.tool) return;
		item.text = visibleText(event.result?.content,3000);
		item.tool.state = event.isError ? "failed" : "done"; publish();
	});
}
