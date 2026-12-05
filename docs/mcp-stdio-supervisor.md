# MCP stdio supervisor

`mcp_stdio_supervisor` launches one third-party MCP stdio server behind a
bounded process boundary. It is a transport supervisor, not an authorization
layer: callers still use the platform bridge or another authenticated client.

```bash
mcp_stdio_supervisor \
  --workdir /run/mcp/private \
  --timeout-seconds 3600 \
  --max-frame-bytes 1048576 \
  --max-output-bytes 16777216 \
  --max-memory-mib 512 \
  --env LOG_LEVEL=info \
  -- /opt/vendor/mcp-server --stdio
```

## Enforced boundary

- the command must be an absolute existing file; there is no shell;
- the child starts in an explicit working directory (a private per-process
  temporary directory when `--workdir` is omitted); a world-writable
  `--workdir` is refused unless it carries the sticky bit;
- the environment is cleared, then only `PATH`, `HOME`, `LANG`, `LC_ALL`,
  `LC_CTYPE`, `TMPDIR`, `TZ` and `SSL_CERT_FILE` are inherited plus explicit
  `--env KEY=VALUE` pairs (at most 16, inherited names cannot be overridden);
- `setrlimit` caps core dumps at zero, address space at `--max-memory-mib`
  (64-4096, default 512), file descriptors at 256, processes at 64, file size
  at the output cap and CPU at the wall-clock timeout plus five seconds;
- the child sets `PR_SET_NO_NEW_PRIVS` and `umask 077`, so setuid helpers and
  group/world-readable files created by it are closed off; it runs in its own
  session;
- stdin and stdout are relayed as newline-delimited frames with a per-frame and
  total output cap; stderr is discarded so it cannot corrupt the protocol;
- a wall-clock timeout kills the child; stdin EOF gives the child two seconds to
  flush and exit, otherwise it is killed and the supervisor exits non-zero.

## Not claimed

Filesystem and network namespaces are not created here. For hostile third-party
servers, wrap this supervisor in a container or `unshare` profile that mounts
only the server binary and its data directory and provides no network route.
Resumable streams and multi-server pooling remain planned.
