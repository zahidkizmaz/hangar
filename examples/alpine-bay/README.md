# Alpine bay

A bay on an image you build yourself: plain Alpine with git, Node and
Claude Code, behind a local Agent Vault.

```sh
docker build -t alpine-agents:2 .
docker save alpine-agents:2 | msb load --tag alpine-agents:2
cp hangar.json ~/.config/hangar/hangar.json   # or merge it into yours
hangar up
hangar exec alpine claude
```

The image carries its own tools, so the bay lists no `apps` or
`packages`: those install with nix, which this image doesn't have. Add
`"apps": ["claude-code"]` and `up` refuses the bay before creating it.
What an image needs to be a bay is in
[Custom images](../../docs/configuration.md#custom-images); setting up
the vault is in [local-agent-vault](../local-agent-vault/README.md).
