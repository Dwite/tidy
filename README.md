# tidy

A native macOS app, written in Rust, for arranging the Home Screen of a connected iPhone.

Work in progress.

## Let a model ask, you decide: `tidy mcp` and `tidy approve`

`tidy mcp` is an [MCP](https://modelcontextprotocol.io) server on stdio. A model client can read
the Home Screen, plan changes and ask for them. It cannot write: it holds a read-only view of the
phone, and a change waits in a queue until you approve it with `tidy approve` in a terminal.

Try it on the simulated Demo phone (no iPhone needed). Add this to your MCP client's config
(Claude Desktop's `claude_desktop_config.json`, Claude Code's `.mcp.json`, and others use this shape):

```json
{
  "mcpServers": {
    "tidy": {
      "command": "tidy",
      "args": ["mcp", "--demo"]
    }
  }
}
```

Use the full path to the `tidy` binary when it is not on the client's `PATH`. Claude Code can add
it with `claude mcp add tidy -- tidy mcp --demo`.

Then, in a terminal, decide what the model asked for:

```text
tidy approve --demo               # list the requests that wait, with tidy's own change lines
tidy approve --demo <request>     # read the phone again, show the changes, ask, then write
tidy demo read                    # the Demo phone shows the change
```

`tidy approve` asks you to type `apply <n>` (`n` is the number of changes shown). It refuses a
pipe or a script, and it exits 1 when you say no.

Both commands keep their queue in the tidy folder: `--root <dir>`, else `$TIDY_HOME`, else
`~/Library/Application Support/tidy` on macOS (`~/.local/share/tidy` elsewhere); the Demo phone
uses its `demo` folder inside it. The server and `tidy approve` must use the same folder, so pass
the same `--root` to both (add `"--root", "<dir>"` to `args`) when you do not use the default.
A request waits 10 minutes for you.

Both work on the Demo phone only in this version. Without `--demo`, `tidy mcp` and `tidy approve`
refuse before they open a phone: an MCP server for a real phone waits until tidy has done its
first write and read-back on a real phone.
