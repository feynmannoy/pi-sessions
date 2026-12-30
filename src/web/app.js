"use strict";
const $ = id => document.getElementById(id);
const token = location.hash.slice(1) || sessionStorage.getItem("pis-web-token") || "";
if (location.hash && /^[0-9a-f]{48}$/.test(token)) {
    sessionStorage.setItem("pis-web-token",token);
    history.replaceState(null,"",location.pathname);
}
const labels = {idle:"已连接 · 可以发送",working:"Pi 正在处理…",thinking:"Pi 正在思考…",replying:"Pi 正在回复…"};
let windows = [], selected, visible, sending = false, connected = false, pending;
const request = (url, options = {}) => fetch(url, {...options,headers:{Authorization:`Bearer ${token}`,...options.headers}});
const current = () => windows.find(item => String(item.window) === selected);
function controls() {
    const item = current();
    $("prompt").disabled = !connected || !item;
    $("send").disabled = !connected || !item || item.state.status !== "idle" || sending || !!pending || !$("prompt").value.trim();
}
function render() {
    const select = $("windows"), list = windows.map(({window,state}) => [String(window),state.title]);
    if (JSON.stringify([...select.options].map(o=>[o.value,o.text])) !== JSON.stringify(list)) {
        select.replaceChildren(...(list.length ? list.map(([id,title])=>new Option(title,id)) : [new Option("等待 Pi 窗口","")]));
    }
    if (!list.some(([id])=>id===selected)) selected = list[0]?.[0];
    select.value = selected ?? ""; select.disabled = !connected || !list.length;
    const state = current()?.state;
    if (visible?.session !== state?.session || visible?.window !== selected) { $("prompt").value = ""; pending = undefined; }
    if (pending && (state.status !== "idle" || JSON.stringify(state.items) !== pending.items || Date.now() > pending.expires)) pending = undefined;
    $("directory").textContent = state?.directory ?? "";
    $("status").textContent = !connected ? "与本机服务的连接已断开" : !state ? "请从启用网页的 pis 打开一个新窗口。" : state.status.startsWith("tool:") ? `正在调用工具 · ${state.status.slice(5)}` : (labels[state.status] ?? "Pi 正在处理…");
    const view = JSON.stringify([state?.items,state?.partial]);
    if (visible?.view !== view) {
        const thread = $("thread"), atEnd = thread.scrollHeight-thread.scrollTop-thread.clientHeight < 60;
        const items = state ? [...state.items,...(state.partial ? [{kind:"assistant",text:state.partial}] : [])] : [];
        thread.replaceChildren(...items.map(item => {
            const article = document.createElement("article"), name = document.createElement("small"), text = document.createElement("p");
            article.dataset.kind = item.kind;
            name.textContent = {user:"你",assistant:"Pi",tool:"工具结果"}[item.kind] || "Pi";
            text.textContent = item.text; article.append(name,text); return article;
        }));
        if (atEnd || visible?.session !== state?.session) thread.scrollTop = thread.scrollHeight;
    }
    visible = {session:state?.session, window:selected, view}; controls();
}
async function refresh() {
    try {
        const response = await request("/api/windows");
        if (response.status === 401) { $("status").textContent = "请使用终端 `pis --web-url` 给出的完整链接。"; return; }
        if (!response.ok) throw Error();
        windows = await response.json(); connected = true; render();
    } catch { connected = false; render(); }
    setTimeout(refresh,300);
}
$("windows").onchange = () => { selected = $("windows").value; render(); };
$("prompt").oninput = controls;
$("compose").onsubmit = async event => {
    event.preventDefault(); if ($("send").disabled) return;
    const target = current(), text = $("prompt").value, session = target.state.session;
    sending = true; $("error").hidden = true; controls();
    try {
        const response = await request(`/api/windows/${target.window}/prompt`,{method:"POST",headers:{"Content-Type":"application/json"},body:JSON.stringify({session,text})});
        if (!response.ok) throw Error(await response.text());
        if (current()?.window === target.window && current()?.state.session === session) {
            if ($("prompt").value === text) $("prompt").value = "";
            pending = {items:JSON.stringify(target.state.items),expires:Date.now()+2000};
        }
    } catch (error) {
        $("error").textContent = error instanceof TypeError ? "连接中断，发送结果未知。请先检查会话，不要直接重发。" : error.message;
        $("error").hidden = false;
    } finally { sending = false; controls(); }
};
refresh();
