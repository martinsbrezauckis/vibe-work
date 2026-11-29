---
name: secrets
description: Use secret_list and secret_run for vault keys without exposing values; save a key shown on a web page.
---

Vault values never reach the agent. `mcp_vw` tools run inside `run_typescript`:

```ts
const { secrets } = await tools.mcp_vw.secret_list({}); // [{ id, name, fields }]: names only
```

`secret_run` needs at least one secret mapping in `env` or it refuses.
Use the user's own program/interpreter, never the selected Vibe installation.
Scripts without secrets run with shell or process tools.

```ts
const result = await tools.mcp_vw.secret_run({
  program: "npm",                    // program on PATH or a path; no shell
  args: ["run", "deploy"],           // its arguments, one per item
  env: [{ name: "STRIPE_API_KEY", secret: "Stripe test key" }], // which secret goes into which variable
  purpose: "deploy the site to staging", // context in the tool call
});
// { exitCode, stdout, stderr } or { status: "running", requestId } while running.
// tools.mcp_vw.secret_run_status({ requestId }) reads it later (60 s/program);
// another secret_run starts it again.
```

1. The vault asks the user when the secret's permission needs it.
2. Code given inline (`sh -c`, `python -c`, `node -e`) is refused; a script file in the project runs (`program: "sh", args: ["deploy.sh"]`).
3. Output that contains a value comes back as `[secret withheld: vaultValue]`.
4. The user adds secrets in Vibe Work (Settings > Project secrets); one that is missing is not in `secret_list`.
5. **Saving keys:** A secret can go straight from its source into the vault without entering the chat: use browser_capture_secret with a browser_read ref, or secret_capture_command with a program and arguments, and give the entry a name. For Chrome/Edge, add `target`, this chat's `sessionId` and that read's `tabId`; older helpers refuse until updated. Card number, security code, expiry and PIN cannot be captured. The user can choose **Save to vault** in the toolbar, narrow **Browser options**, or a selection right-click. The key appears in `secret_list`.
6. **A key for an MCP server:** the user adds the server in Tools and picks the saved key; "Always allow" starts it without a prompt each time. A server brought from another agent asks the user at its first use. The MCP label only helps the user find the key; it changes no permission.
7. Vibe Work refuses some commands before they run as a safety reminder (deleting your home or a drive, disk tools, shutdown, rules the user added); the refusal names the reason. The user may run it in their terminal.
8. Settings > Network keeps proxy sign-in in the vault, hidden from the agent. Agent commands receive proxy addresses without the sign-in.
