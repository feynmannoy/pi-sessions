import type { AgentActivityOutcome, ExtensionAPI } from "@earendil-works/pi-coding-agent";

export default function (pi: ExtensionAPI) {
	const picker = process.env.PIS_TMUX_PICKER;
	const pane = process.env.TMUX_PANE;
	if (picker && pane) {
		let outcome: AgentActivityOutcome | undefined;
		pi.on("session_start", async (event, ctx) => {
			await pi.exec("tmux", ["set-option", "-w", "-t", pane, "@pis-file", ctx.sessionManager.getSessionFile() ?? ""]);
			if (event.reason !== "reload") {
				await pi.exec("tmux", ["set-option", "-wu", "-t", pane, "@pis-state"]);
			}
		});
		pi.on("agent_start", async () => {
			outcome = undefined;
			await pi.exec("tmux", ["set-option", "-w", "-t", pane, "@pis-state", "working"]);
		});
		pi.on("agent_before_settle", (event) => {
			outcome = event.outcome;
		});
		pi.on("agent_settled", async (event) => {
			const clear = `set-option -wu -t ${pane} @pis-state`;
			if (event.aborted || outcome !== "completed") {
				await pi.exec("tmux", ["set-option", "-wu", "-t", pane, "@pis-state"]);
				return;
			}
			// Mark only if this window isn't being viewed, including detached sessions.
			await pi.exec("tmux", ["if-shell", "-F", "-t", pane,
				"#{?window_active,#{?session_attached,0,1},1}",
				`set-option -w -t ${pane} @pis-state complete`, clear,
			]);
		});
	}

	pi.registerCommand("back", {
		description: "Return to the Pi session browser",
		handler: async (_args, ctx) => {
			if (!picker) {
				ctx.shutdown();
				return;
			}
			const current = pane && await pi.exec("tmux", ["display-message", "-p", "-t", pane, "#{@pis-picker}"]);
			const target = current && current.code === 0 && current.stdout.trim() || picker;
			const result = await pi.exec("tmux", ["select-window", "-t", target]);
			if (result.code !== 0) ctx.ui.notify(result.stderr.trim() || "Could not return to pis", "error");
		},
	});
}
