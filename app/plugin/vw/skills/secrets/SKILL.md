---
name: secrets
description: Use secret_list and secret_run for vault keys without exposing values; save a key shown on a web page.
---

Vault values never reach the agent. `mcp_vw` tools run in `run_typescript`:

```ts
const { secrets } = await tools.mcp_vw.secret_list({}); // [{ id, name, fields }]: names only
```

`secret_run` needs at least one secret mapping in `env` or it refuses. Use the user's own program/interpreter, never the selected Vibe installation. Scripts without secrets run with shell or process tools.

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

`timeoutSeconds` (default 120, max 900) stops the program; `cwd` is a folder in the chat folder; an `env` item's `field` picks a secret field other than the main value. `secret_run_status` waits up to 25 s; a collected result stays for 15 minutes.

1. The vault asks the user when the secret's permission needs it.
2. Inline code is refused: `sh -c`, `cmd /c`, `powershell -Command`, `python -c`, `node -e`, `perl -e`, and any `awk`, `sed`, `jq` or `find -exec`. Write it into a script file in the project and run that file (`program: "sh", args: ["deploy.sh"]`).
3. Output that contains a value comes back as `[secret withheld: vaultValue]`.
4. The user adds secrets in Settings > Project secrets; a missing one is not in `secret_list`.
5. **Saving keys:** A secret can go straight from its source into the vault without entering the chat: use browser_capture_secret with a browser_read ref, or secret_capture_command with a program and arguments, and give the entry a name. For Chrome/Edge, add `target`, this chat's `sessionId` and that read's `tabId`; older helpers refuse until updated. Safari and Firefox refuse: read the page in the Vibe Work browser or ask the user to use Save to vault. `secret_capture_command` stores the program's stdout (stderr is dropped) only if it exits cleanly; `timeoutSeconds` 1-30 (default 20); `format` `exact` or `singleLine`. Accept edits asks first; Full access saves without a card. An existing name always asks. Card number, security code, expiry and PIN cannot be captured. The user can also choose **Save to vault** (toolbar, **Browser options**, right-click). The key appears in `secret_list`.
6. **A key for an MCP server:** the user adds the server in Tools and picks the saved key; "Always allow" starts it without a prompt. A server brought from another agent asks at its first use. The MCP label changes no permission.
7. Vibe Work refuses some commands as a safety reminder (deleting your home or a drive, disk tools, shutdown, the user's rules); the refusal names the reason. The user may run it in their terminal.
8. Settings > Network keeps proxy sign-in in the vault; agent commands get proxy addresses without it.
