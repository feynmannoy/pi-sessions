import type { AgentActivityOutcome, ExtensionAPI } from "@earendil-works/pi-coding-agent";
import { autoName } from "./auto-name.ts";

export default function (pi: ExtensionAPI) {
	const picker = process.env.PIS_TMUX_PICKER;
	const pane = process.env.TMUX_PANE;
	const executable = process.env.PIS_EXECUTABLE;
	if (picker && pane && executable) {
		let adding = false;
		pi.registerCommand("add", {
			description: "Open a new Pi session in this directory without closing this one",
			handler: async (_args, ctx) => {
				if (adding) return;
				adding = true;
				const frames = ["◝", "◞", "◟", "◜"];
				let tick = 0;
				const key = "pis-add";
				const draw = () => ctx.ui.setStatus(key,
					ctx.ui.theme.fg("warning", `${frames[tick++ % frames.length]} Starting new session…`));
				const timer = setInterval(draw, 180);
				try {
					draw();
					const result = await pi.exec(executable, ["--pis-add"], { cwd: ctx.cwd });
					if (result.code !== 0) ctx.ui.notify(result.stderr.trim() || "Could not open a new Pi session", "error");
				} catch (error) {
					ctx.ui.notify(`Could not open a new Pi session: ${error}`, "error");
				} finally {
					clearInterval(timer);
					adding = false;
					ctx.ui.setStatus(key, undefined);
				}
			},
		});
	}
	if (picker && pane) {
		const nameSession = autoName(pi);
		const publishName = (name?: string) => pi.exec("tmux", ["set-option", "-w", "-t", pane, "@pis-title",
			(name ?? "").replace(/[\r\n\t]/g, " ")]);
		let outcome: AgentActivityOutcome | undefined;
		pi.on("session_start", async (event, ctx) => {
			await pi.exec("tmux", ["set-option", "-w", "-t", pane, "@pis-file", ctx.sessionManager.getSessionFile() ?? ""]);
			await publishName(pi.getSessionName());
			if (event.reason !== "reload") {
				await pi.exec("tmux", ["set-option", "-wu", "-t", pane, "@pis-state"]);
				await pi.exec("tmux", ["set-option", "-wu", "-t", pane, "@pis-artifacts"]);
			}
		});
		pi.on("session_info_changed", async event => { await publishName(event.name); });
		pi.on("agent_start", async () => {
			outcome = undefined;
			await pi.exec("tmux", ["set-option", "-w", "-t", pane, "@pis-state", "working"]);
		});
		pi.on("agent_before_settle", (event) => {
			outcome = event.outcome;
		});
		pi.on("agent_settled", async (event, ctx) => {
			const clear = `set-option -wu -t ${pane} @pis-state`;
			if (event.aborted || outcome !== "completed") {
				await pi.exec("tmux", ["set-option", "-wu", "-t", pane, "@pis-state"]);
				return;
			}
			nameSession(ctx);
			if (executable) {
				await pi.exec(executable, ["--pis-record-artifacts"], { cwd: ctx.cwd });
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
