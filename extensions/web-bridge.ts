import { constants, existsSync, readFileSync, realpathSync, watch } from "node:fs";
import { open } from "node:fs/promises";
import { createConnection, type Socket } from "node:net";
import { homedir } from "node:os";
import { basename, dirname, join, resolve } from "node:path";
import { createInterface } from "node:readline";
import type { ExtensionAPI, ExtensionContext, ToolDefinition } from "@earendil-works/pi-coding-agent";

type Tool = { id: string; name: string; args: string; progress: string; state: "queued" | "running" | "done" | "failed" | "unfinished" };
type Image = { mimeType: string; data: string };
type Item = { kind: "user" | "assistant" | "progress" | "stopped" | "tool"; text: string; tool?: Tool; image?: Image; attachments?: (Image & { id: string })[] };
type Usage = { total: number; cache: number };
type ModelInfo = { provider: string; id: string; name: string };
type ToolModel = { provider: string; id: string; name?: string };

function modelInfo(model: ToolModel | undefined): ModelInfo | undefined {
	if (!model || typeof model.provider !== "string" || typeof model.id !== "string") return;
	return { provider: model.provider, id: model.id, name: typeof model.name === "string" && model.name ? model.name : model.id };
}

function availableModels(ctx: ExtensionContext): ModelInfo[] {
	const scoped = ctx.scopedModels?.map(entry => entry.model) ?? [];
	const models = scoped.length ? scoped : ctx.modelRegistry?.getAvailable?.() ?? [];
	const seen = new Set<string>(), result: ModelInfo[] = [];
	for (const model of [ctx.model, ...models]) {
		const info = modelInfo(model as ToolModel | undefined);
		if (!info) continue;
		const key = `${info.provider}/${info.id}`;
		if (!seen.has(key)) { seen.add(key); result.push(info); }
	}
	return result;
}

let branchCwd = "", branchAt = 0, branchValue: string | undefined;
function gitBranch(cwd: string): string | undefined {
	const now = Date.now();
	if (cwd === branchCwd && now - branchAt < 1500) return branchValue;
	branchCwd = cwd; branchAt = now; branchValue = undefined;
	let dir = resolve(cwd);
	for (;;) {
		try {
			const marker = readFileSync(join(dir, ".git"), "utf8").trim();
			if (marker.startsWith("gitdir:")) {
				const head = readFileSync(join(resolve(dir, marker.slice(7).trim()), "HEAD"), "utf8").trim();
				branchValue = head.startsWith("ref: refs/heads/") ? head.slice(16) : head.slice(0, 7);
				break;
			}
		} catch {}
		try {
			const head = readFileSync(join(dir, ".git", "HEAD"), "utf8").trim();
			branchValue = head.startsWith("ref: refs/heads/") ? head.slice(16) : head.slice(0, 7);
			break;
		} catch {}
		const parent = dirname(dir);
		if (parent === dir) break;
		dir = parent;
	}
	branchValue = branchValue || undefined;
	return branchValue;
}
type Message = { role: string; content?: unknown; toolCallId?: string; isError?: boolean; usage?: { totalTokens?: number; cacheRead?: number }; stopReason?: string };
function addUsage(sum: Usage, message: Message) {
	const total = message.usage?.totalTokens, cache = message.usage?.cacheRead;
	if (message.role !== "assistant" || typeof total !== "number" || !Number.isSafeInteger(total) || total <= 0) return;
	sum.total += total;
	if (typeof cache === "number" && Number.isSafeInteger(cache) && cache > 0) sum.cache += cache;
}
const limit = 40;
const clip = (text: string, size: number) => text.length <= size ? text : `${text.slice(0,size).toWellFormed()}\n…`;

function visibleText(content: unknown, max: number, commentary?: boolean): string {
	if (typeof content === "string") return commentary ? "" : clip(content,max);
	if (!Array.isArray(content)) return "";
	let text = "";
	for (const block of content) {
		if (block?.type !== "text" || typeof block.text !== "string" || !block.text) continue;
		if (commentary !== undefined && (block.phase === "commentary") !== commentary) continue;
		text += (text ? "\n" : "") + clip(block.text,max);
		if (text.length > max) break;
	}
	return clip(text,max);
}

const maxImageBytes = 2 * 1024 * 1024;
const attachmentEntry = "pis.image";

async function loadAttachment(path: string): Promise<Image> {
	const file = await open(path, constants.O_RDONLY | constants.O_NONBLOCK);
	try {
		const stat = await file.stat();
		const {size} = stat;
		if (!stat.isFile()) throw new Error("请选择普通图片文件。");
		if (size > maxImageBytes) throw new Error("图片不能超过 2 MiB。");
		const buffer = Buffer.allocUnsafe(size + 1);
		let length = 0;
		while (length < buffer.length) {
			const {bytesRead} = await file.read(buffer, length, buffer.length - length);
			if (!bytesRead) break;
			length += bytesRead;
		}
		if (length > size) throw new Error("图片仍在变化，请保存完成后重试。");
		const bytes = buffer.subarray(0, length), starts = (prefix: number[]) => bytes.subarray(0,prefix.length).equals(Buffer.from(prefix));
		const mimeType = starts([137,80,78,71,13,10,26,10]) ? "image/png" : starts([255,216,255]) ? "image/jpeg" :
			["GIF87a","GIF89a"].includes(bytes.toString("latin1",0,6)) ? "image/gif" :
			bytes.toString("latin1",0,4) === "RIFF" && bytes.toString("latin1",8,12) === "WEBP" ? "image/webp" : undefined;
		if (!mimeType) throw new Error("只支持 PNG、JPEG、GIF 和 WebP 图片。");
		return {mimeType,data:bytes.toString("base64")};
	} finally { await file.close(); }
}

function validImage(value: unknown): value is Image {
	const image = value as Image | undefined;
	return !!image && ["image/png", "image/jpeg", "image/gif", "image/webp"].includes(image.mimeType) &&
		typeof image.data === "string" && image.data.length > 0 && image.data.length <= Math.ceil(maxImageBytes / 3) * 4;
}

function readImages(content: unknown): Image[] {
	return Array.isArray(content) ? content.filter(block => block?.type === "image" && validImage(block))
		.slice(0,4).map(({mimeType,data}) => ({mimeType,data})) : [];
}

function argsText(name: string, args: unknown): string {
	if (!args || typeof args !== "object") return "";
	const input = args as Record<string, unknown>;
	const preview: Record<string, unknown> = {};
	for (const key of ["path", "command", "query", "url", "pattern"]) {
		if (typeof input[key] === "string") preview[key] = clip(input[key], 360);
	}
	if (name === "write" && typeof input.content === "string") preview.content = clip(input.content, 700);
	if (name === "edit") {
		const edits = Array.isArray(input.edits) ? input.edits.slice(0, 3) : [input];
		preview.edits = edits.flatMap(edit => edit && typeof edit === "object" ? [{
			oldText: typeof edit.oldText === "string" ? clip(edit.oldText, 230) : undefined,
			newText: typeof edit.newText === "string" ? clip(edit.newText, 230) : undefined,
		}] : []);
	}
	return JSON.stringify(preview);
}

type Option = { id: string; label: string; description?: string };
type Choice = { id: string; round: number; toolCallId?: string; title: string; detail?: string; options: Option[] };
type Outcome = { status: "selected"; optionId: string } | { status: "cancelled" | "expired" };
const choiceChannel = "pis:choice";
const choiceId = (id: unknown): id is string => typeof id === "string" && /^[a-zA-Z0-9_-]{1,80}$/.test(id);
function choiceText(value: unknown, max: number): value is string {
	return typeof value === "string" && value.length <= max && !!value.trim() && Buffer.byteLength(value) <= max &&
		value.isWellFormed() && !/[\x00-\x08\x0b-\x1f\x7f-\x9f\u061c\u200e\u200f\u202a-\u202e\u2066-\u2069]/u.test(value);
}
function parseChoice(raw: any, round: number): Choice | undefined {
	if (!raw || !choiceId(raw.id) || !choiceText(raw.title, 512) ||
		(raw.detail !== undefined && !choiceText(raw.detail, 8192)) ||
		(raw.toolCallId !== undefined && !choiceText(raw.toolCallId, 160)) ||
		!Array.isArray(raw.options) || raw.options.length < 2 || raw.options.length > 20) return;
	const options: Option[] = [], ids = new Set<string>();
	for (const option of raw.options) {
		if (!option || !choiceId(option.id) || ids.has(option.id) || !choiceText(option.label, 512) ||
			(option.description !== undefined && !choiceText(option.description, 512))) return;
		ids.add(option.id);
		options.push({id:option.id,label:option.label,description:option.description});
	}
	return {id:raw.id,round,title:raw.title,detail:raw.detail,toolCallId:raw.toolCallId,options};
}

export default function (pi: ExtensionAPI) {
	const path = process.env.PIS_WEB_SOCKET;
	if (!path) return;
	let ctx: ExtensionContext | undefined;
	let items: Item[] = [], partial = "", partialProgress = "", phase = "idle", busyUntil = 0;
	let userOrdinal = 0, round = 0, runActive = false, firstUser = false, stopping = false, thinkingAt = 0, usage: Usage = {total:0,cache:0};
	let notify: string | undefined, completed = false;
	let timer: ReturnType<typeof setTimeout> | undefined, startupProbe: ReturnType<typeof setTimeout> | undefined;
	let sessionId: string | undefined, terminalPrompts = 0;
	let choice: Choice | undefined;
	let receipt: { choice: Choice; outcome: Outcome; turnOffset: number } | undefined;
	let lastWebSelection: string | undefined;
	function settleChoice(outcome: Outcome) {
		if (!choice) return;
		receipt = {choice,outcome,turnOffset:0};
		choice = undefined;
		publish();
	}
	function cancelChoice() {
		if (!choice) return;
		const {id} = choice;
		pi.events.emit(choiceChannel, {version:1,type:"cancel",id});
		if (choice?.id === id) settleChoice({status:"cancelled"});
	}
	const unlistenChoice = pi.events?.on(choiceChannel, (event: any) => {
		if (event?.version !== 1) return;
		if (event.type === "open" && !choice && runActive && ctx && ctx.sessionManager.getSessionId() === sessionId && !ctx.isIdle() && !stopping) {
			const next = parseChoice(event.choice, round);
			if (next && next.id !== receipt?.choice.id) {
				choice = next;
				// In-process only: let the owner arm its timeout after a valid offer.
				if (typeof event.activate === "function") event.activate();
				publish();
			}
		}
		if (event.type !== "settled" || !choice || event.id !== choice.id) return;
		if (event.status === "selected" && choice.options.some(option => option.id === event.optionId)) {
			if (event.source === "web") lastWebSelection = event.optionId;
			settleChoice({status:"selected",optionId:event.optionId});
		} else if (event.status === "cancelled" || event.status === "expired") settleChoice({status:event.status});
	});
	const append = (item: Item) => { items.push(item); if (items.length > limit) items.shift(); };
	const toolItem = (id: string) => items.findLast(item => item.tool?.id === id);
	function ensureTool(id: string, name: string, args: unknown): Item & {tool: Tool} {
		const found = toolItem(id);
		if (found?.tool) return found as Item & {tool: Tool};
		const item = {kind:"tool" as const,text:"",tool:{id,name:clip(name,80),args:argsText(name,args),progress:"",state:"queued" as const}};
		append(item);
		return item;
	}
	function record(message: Message) {
		if (message.role === "user" || message.role === "assistant") {
			if (message.role === "assistant") {
				const progress = visibleText(message.content,4000,true);
				if (progress) append({kind:"progress",text:progress});
			}
			const text = visibleText(message.content,4000,message.role === "assistant" ? false : undefined);
			if (message.role === "user") userOrdinal++;
			const attachments = message.role === "user" ? readImages(message.content).map((image,index) => ({...image,id:`upload-${userOrdinal}-${index}`})) : [];
			if (text || attachments.length) append({kind:message.role,text,attachments:attachments.length ? attachments : undefined});
			if (message.role === "assistant" && Array.isArray(message.content)) {
				for (const block of message.content) {
					if (block?.type === "toolCall" && typeof block.id === "string") ensureTool(block.id,block.name,block.arguments);
				}
			}
		} else if (message.role === "toolResult" && message.toolCallId) {
			const item = toolItem(message.toolCallId);
			if (!item?.tool) return;
			item.text = visibleText(message.content,3000);
			if (item.tool.name === "read") item.image = readImages(message.content)[0];
			item.tool.state = message.isError || item.tool.state === "failed" ? "failed" : "done";
		}
	}
	function recordAttachment(data: unknown) {
		const entry = data as {toolCallId?: unknown; content?: unknown} | undefined;
		if (typeof entry?.toolCallId !== "string") return;
		const item = toolItem(entry.toolCallId);
		if (item?.tool?.name === "attach_image") item.image = readImages(entry.content)[0];
	}
	pi.registerTool({
		name:"attach_image", label:"附上图片",
		description:"Attach a local PNG, JPEG, GIF or WebP (up to 2 MiB) to the pis web reply. Use for screenshots the user should see. The image is not sent to the model; use read separately if you need to inspect it.",
		parameters:{type:"object",properties:{path:{type:"string",description:"Path to the saved image, relative to the working directory or absolute"}},required:["path"],additionalProperties:false} as ToolDefinition["parameters"],
		async execute(id, {path}, signal, _update, toolCtx) {
			const session = toolCtx.sessionManager.getSessionId();
			const file = resolve(toolCtx.cwd, path.startsWith("~/") ? join(homedir(),path.slice(2)) : path);
			const image = await loadAttachment(file);
			signal?.throwIfAborted();
			if (session !== sessionId) throw new Error("会话已切换，请重试。");
			// Custom session entries are persisted but never included in the model context.
			const data = {role:"pisImage",toolCallId:id,content:[{type:"image",...image}]};
			pi.appendEntry(attachmentEntry,data);
			recordAttachment(data);
			publish();
			return {content:[{type:"text",text:`已附上图片：${basename(file)}`}],details:{}};
		},
	});
	function settleTools() {
		for (const {tool} of items) if (tool && (tool.state === "queued" || tool.state === "running")) tool.state = "unfinished";
	}
	function schedule() {
		if (!timer) timer = setTimeout(() => { timer = undefined; publish(); },100);
	}
	const sentImages = new Map<string,string>();
	let socket: Socket | undefined, connected = false, draining = false, closed = false, updated = 0;
	const write = (frame: object) => { if (connected && socket && !socket.destroyed) socket.write(`${JSON.stringify(frame)}\n`); };
	function publish() {
		if (!ctx || !connected || !socket || draining || ctx.sessionManager.getSessionId() !== sessionId) return;
		if (socket.writableLength > 256 * 1024) {
			draining = true;
			socket.once("drain", () => { draining = false; publish(); });
			return;
		}
		const running = items.flatMap(({tool}) => tool?.state === "running" ? [tool.name] : []);
		const contextUsage = phase === "idle" ? ctx.getContextUsage?.() : undefined;
		const context = contextUsage?.percent ?? undefined;
		const contextTokens = typeof contextUsage?.tokens === "number" ? contextUsage.tokens : undefined;
		const contextWindow = typeof contextUsage?.contextWindow === "number" && contextUsage.contextWindow > 0 ? contextUsage.contextWindow : undefined;
		// Keep only recent attachments in live state, and send each binary once per connection.
		let imageCount = 0, attachmentsLeft = 16;
		for (let i = items.length - 1; i >= 0; i--) {
			if (items[i].image && ++imageCount > 4) delete items[i].image;
			if (items[i].attachments) {
				items[i].attachments = items[i].attachments!.slice(0,attachmentsLeft);
				attachmentsLeft -= items[i].attachments!.length;
			}
		}
		const activeImages = new Set<string>();
		const imageFrame = <T extends Image>(id: string, image: T) => {
			activeImages.add(id);
			if (sentImages.get(id) === image.data) return {...image,data:undefined};
			sentImages.set(id,image.data);
			return image;
		};
		const snapshotItems = items.map(item => ({...item,
			image: item.image && imageFrame(item.tool!.id,item.image),
			attachments: item.attachments?.map(image => imageFrame(image.id,image)),
		}));
		for (const id of sentImages.keys()) if (!activeImages.has(id)) sentImages.delete(id);
		write({type:"state",snapshot:{session:ctx.sessionManager.getSessionId(),title:pi.getSessionName() ?? "未命名会话",
			window:process.env.PIS_WEB_WINDOW,file:ctx.sessionManager.getSessionFile(),updated,directory:ctx.cwd,items:snapshotItems,status:choice ? "waiting_choice" : terminalPrompts ? "waiting_terminal" : running.length ? `tool:${running.join("、")}` : phase,partial,
			choice,choiceReceipt:receipt,canAbort:runActive && !ctx.isIdle(),stopping:stopping || undefined,
			acceptsImages:true,round,partialProgress,thinkingSeconds:phase === "thinking" && thinkingAt ? Math.floor((Date.now()-thinkingAt)/1000) : undefined,
			model:modelInfo(ctx.model as ToolModel | undefined),models:availableModels(ctx),thinkingLevel:pi.getThinkingLevel?.() ?? ctx.thinkingLevel ?? "",branch:gitBranch(ctx.cwd),
			usage:{...(usage.total ? {total:usage.total,cache:usage.cache || undefined} : {}),context,contextTokens,contextWindow}}});
	}
	function reconcile(next: ExtensionContext) {
		ctx = next; sessionId = next.sessionManager.getSessionId(); partial = partialProgress = ""; phase = next.isIdle() ? "idle" : "working"; busyUntil = 0;
		items = []; sentImages.clear(); usage = {total:0,cache:0}; thinkingAt = 0;
		const branch = next.sessionManager.getBranch();
		const lastUser = branch.findLastIndex(entry => entry.type === "message" && entry.message.role === "user");
		if (lastUser >= 0) for (const entry of branch.slice(lastUser + 1)) if (entry.type === "message") addUsage(usage,entry.message);
		const start = Math.max(0,branch.length - limit * 3);
		userOrdinal = branch.slice(0,start).filter(entry => entry.type === "message" && entry.message.role === "user").length;
		for (const entry of branch.slice(start)) {
			if (entry.type === "message") record(entry.message);
			if (entry.type === "custom" && entry.customType === attachmentEntry) recordAttachment(entry.data);
		}
		settleTools();
		publish();
	}
	function connect() {
		if (closed || socket || !path || !existsSync(path)) return;
		const peer = createConnection(path);
		socket = peer;
		const input = createInterface({ input: peer, crlfDelay: Infinity });
		peer.on("connect", () => { clearTimeout(startupProbe); connected = true; if (ctx) reconcile(ctx); });
		peer.on("error", () => {}); // Close handles cleanup; no retry timer when the server is off.
		input.on("error", () => {}); // readline also forwards the socket error.
		peer.on("close", () => {
			const wasConnected = connected;
			socket = undefined; connected = false; draining = false; input.close();
			notify = undefined;
			clearTimeout(timer); timer = undefined; items = []; sentImages.clear(); partial = partialProgress = "";
			if (wasConnected) connect(); // Cover a restart whose socket appeared before close fired.
		});
		input.on("line", onCommand);
	}
	function onCommand(line: string) {
		let request;
		try { request = JSON.parse(line); } catch { return; }
		if (!Number.isSafeInteger(request?.request)) return;
		const ack = (error?: string, queued = false) => write({type:"ack",request:request.request,error,queued});
		if (!ctx || request.session !== ctx.sessionManager.getSessionId()) return ack("终端已切换会话，请重新打开。");
		if (request.type === "rename") {
			if (typeof request.name !== "string" || !request.name.trim() || [...request.name].length > 80 || /[\u0000-\u001f\u007f]/u.test(request.name)) return ack("会话名无效。");
			try { pi.setSessionName(request.name); publish(); ack(); } catch { ack("Pi 没有保存会话名。"); }
			return;
		}
		if (request.type === "set_model") {
			if (!ctx.isIdle() || phase !== "idle" || Date.now() < busyUntil) return ack("Pi 正在处理消息，请等本轮结束。");
			if (typeof request.provider !== "string" || typeof request.id !== "string") return ack("模型信息无效。");
			const scoped = ctx.scopedModels?.map(entry => entry.model) ?? [];
			const models = scoped.length ? scoped : ctx.modelRegistry?.getAvailable?.() ?? [];
			const model = models.find(item => item?.provider === request.provider && item?.id === request.id);
			if (!model) return ack("这个模型当前不可用。");
			pi.setModel(model).then(ok => {
				if (!ok) return ack("Pi 无法使用这个模型，请检查凭据。");
				publish(); ack();
			}, () => ack("切换模型失败。"));
			return;
		}
		if (request.type === "choice") {
			const {choiceId, optionId} = request;
			if (!choice || request.session !== sessionId || stopping || !runActive || ctx.isIdle() || request.round !== round || choice.round !== round ||
				choice.id !== choiceId || !choice.options.some(option => option.id === optionId)) return ack("选择已变更或结束，请查看最新状态。");
			lastWebSelection = undefined;
			pi.events.emit(choiceChannel, {version:1,type:"submit",id:choiceId,optionId});
			return ack(lastWebSelection === optionId ? undefined : "审批方未接收该选项，请查看最新状态。");
		}
		if (request.type === "abort") {
			if (request.round !== round || request.session !== sessionId || !runActive || ctx.isIdle()) return ack("这轮回复已结束。");
			if (!stopping) {
				stopping = true;
				try { ctx.abort(); } catch { stopping = false; return ack("Pi 无法停止这轮回复。"); }
				cancelChoice(); publish();
			}
			return ack();
		}
		if (request.type !== "prompt") return ack("不支持此操作。");
		if (request.file !== undefined) {
			const file = ctx.sessionManager.getSessionFile();
			try { if (!file || realpathSync(file) !== request.file) return ack("终端已切换会话，请重新打开。"); }
			catch { return ack("原会话文件不可用。"); }
		}
		const images = request.images ?? [];
		if (!Array.isArray(images) || images.length > 4 || !images.every(validImage) ||
			typeof request.text !== "string" || Buffer.byteLength(request.text) > 8192 ||
			(!request.text.trim() && !images.length)) return ack("消息或图片无效。");
		const queued = !ctx.isIdle();
		try {
			const content = images.length ? [
				...(request.text ? [{type:"text" as const,text:request.text}] : []),
				...images.map(({mimeType,data}: Image) => ({type:"image" as const,mimeType,data})),
			] : request.text;
			pi.sendUserMessage(content,{expandPromptTemplates:false,deliverAs:"followUp"});
			if (typeof request.notify === "string" && /^[a-f0-9]{48}$/.test(request.notify)) notify = request.notify;
			if (!queued && phase === "idle") phase = "working";
			publish(); ack(undefined,queued);
		} catch { ack("Pi 拒绝了这条消息。"); }
	}
	// The private tmux socket directory already exists, even before the web socket does.
	let watcher: ReturnType<typeof watch> | undefined;
	try {
		watcher = watch(dirname(path),{persistent:false},(_event,name) => {
			if (!name || name === basename(path)) connect();
		});
		watcher.on("error", () => watcher?.close());
	} catch {} // An unavailable web socket directory must not prevent Pi from starting.
	connect();
	// Cover the small gap before macOS finishes arming the directory watch.
	if (watcher && !socket) { startupProbe = setTimeout(connect,100); startupProbe.unref(); }

	function changeSession(_event: unknown, next: ExtensionContext) {
		cancelChoice(); receipt = undefined; terminalPrompts = 0; stopping = runActive = firstUser = completed = false;
		notify = undefined;
		ctx = next; sessionId = next.sessionManager.getSessionId();
		if (connected) reconcile(next);
	}
	pi.on("session_start", changeSession);
	pi.on("session_tree", changeSession);
	pi.on("session_info_changed", () => publish());
	pi.on("model_select", (_event,next) => { ctx = next; publish(); });
	pi.on("thinking_level_select", (_event,next) => { ctx = next; publish(); });
	pi.on("ui_prompt_start", () => { terminalPrompts++; publish(); });
	pi.on("ui_prompt_end", () => { terminalPrompts = Math.max(0,terminalPrompts-1); publish(); });
	pi.on("session_shutdown", () => { closed = true; cancelChoice(); unlistenChoice?.(); watcher?.close(); clearTimeout(startupProbe); clearTimeout(timer); socket?.destroy(); });
	pi.on("agent_start", () => {
		round++; runActive = firstUser = true; stopping = completed = false; if (!connected) return;
		thinkingAt = 0; usage = {total:0,cache:0}; updated = Date.now(); phase = "working"; publish();
	});
	pi.on("agent_before_settle", event => { completed = event.outcome === "completed"; });
	pi.on("agent_settled", (_event,next) => {
		const recipient = completed && !stopping && !_event.aborted ? notify : undefined;
		notify = undefined; completed = false;
		runActive = firstUser = false;
		cancelChoice();
		if (sessionId !== next.sessionManager.getSessionId()) { changeSession(_event,next); return; }
		if (!connected) { ctx = next; stopping = false; return; }
		if (stopping) {
			if (partialProgress) append({kind:"progress",text:partialProgress});
			if (partial) append({kind:"assistant",text:partial});
			append({kind:"stopped",text:"已停止回复"});
		}
		ctx = next; partial = partialProgress = ""; phase = "idle"; busyUntil = 0; stopping = false; settleTools(); publish();
		if (recipient) write({type:"completed",session:sessionId,round,notify:recipient});
	});
	pi.on("message_update", ({message,assistantMessageEvent}) => {
		if (!connected) return;
		const type = assistantMessageEvent.type;
		// The web client receives phase and elapsed time, never private thinking text.
		if (type === "thinking_start" || (type === "thinking_delta" && phase !== "thinking")) thinkingAt = Date.now();
		if (type === "thinking_start" || type === "thinking_delta") phase = "thinking";
		if (type === "thinking_end" && phase === "thinking") phase = "working";
		if (type.startsWith("text_")) {
			phase = "replying";
			partial = visibleText(message.content,4000,false);
			partialProgress = visibleText(message.content,4000,true);
		}
		schedule();
	});
	pi.on("message_end", ({message}) => {
		if ((runActive || receipt) && message.role === "user") {
			// Pi can deliver a follow-up within the same agent run.
			if (runActive && !firstUser) { round++; cancelChoice(); }
			firstUser = false;
			if (receipt && ++receipt.turnOffset >= limit) receipt = undefined;
		}
		if (!connected) return;
		record(message); addUsage(usage,message); updated = Date.now();
		if (message.role === "assistant") { partial = partialProgress = ""; phase = "working"; }
		publish();
	});
	pi.on("tool_execution_start", event => {
		if (!connected) return;
		const {tool} = ensureTool(event.toolCallId,event.toolName,event.args);
		tool.args = argsText(event.toolName,event.args); tool.state = "running"; publish();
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
		if (item.tool.name === "read") item.image = readImages(event.result?.content)[0];
		item.tool.state = event.isError ? "failed" : "done"; publish();
	});
}
