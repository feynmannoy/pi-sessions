import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";

export default function (pi: ExtensionAPI) {
	const picker = process.env.PIS_TMUX_PICKER;
	const pane = process.env.TMUX_PANE;
	if (picker && pane) {
		pi.on("session_start", async (_event, ctx) => {
			await pi.exec("tmux", ["set-option", "-w", "-t", pane, "@pis-file", ctx.sessionManager.getSessionFile() ?? ""]);
		});
	}

	pi.registerCommand("back", {
		description: "Return to the Pi session browser",
		handler: async (_args, ctx) => {
			if (!picker) {
				ctx.shutdown();
				return;
			}
			const result = await pi.exec("tmux", ["select-window", "-t", picker]);
			if (result.code !== 0) ctx.ui.notify(result.stderr.trim() || "Could not return to pis", "error");
		},
	});
}
