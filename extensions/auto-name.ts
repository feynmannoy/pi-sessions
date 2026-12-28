import type { ExtensionAPI, ExtensionContext } from "@earendil-works/pi-coding-agent";

function shortName(text: string) {
	return [...text.replace(/[\x00-\x1f\x7f\s]+/gu, " ").trim()].slice(0, 8).join("").trimEnd();
}

export function autoName(pi: ExtensionAPI) {
	let attempted = false;
	let firstInput = "";
	pi.on("session_start", (_event, ctx) => {
		firstInput = "";
		attempted = ctx.sessionManager.getEntries().some(entry =>
			entry.type === "message" && entry.message.role === "user"
		);
	});
	pi.on("input", event => {
		if (!attempted && event.source !== "extension" && !event.streamingBehavior) {
			firstInput = shortName(event.text);
		}
	});

	return (ctx: ExtensionContext) => {
		if (attempted) return;
		attempted = true;
		if (pi.getSessionName() || process.env.PIS_AUTO_NAME === "0" || !firstInput) return;
		const users = ctx.sessionManager.getBranch().filter(entry =>
			entry.type === "message" && entry.message.role === "user"
		);
		if (users.length === 1) pi.setSessionName(firstInput);
	};
}
