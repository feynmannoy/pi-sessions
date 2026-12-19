import type { ExtensionAPI } from "@earendil-works/pi-coding-agent";

export default function (pi: ExtensionAPI) {
	pi.registerCommand("back", {
		description: "Return to the Pi session browser",
		handler: async (_args, ctx) => {
			ctx.shutdown();
		},
	});
}
