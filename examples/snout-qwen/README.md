# Snout Qwen Example

This example runs `snout` against Qwen through the OpenAI-compatible
provider.

The committed `.env` file contains placeholders only. For a real run, copy it
to `.env.local`, fill in the values from Alibaba Model Studio, and keep
`.env.local` uncommitted.

```sh
cp examples/snout-qwen/.env examples/snout-qwen/.env.local
```

Run from the workspace root:

```sh
cargo run -p snout-cli -- run \
  --provider qwen \
  --env-file examples/snout-qwen/.env.local \
  --path examples/snout-qwen \
  --format jsonl \
  "Reply with exactly: snout qwen ok"
```

`QWEN_MODEL` may be either a bare model name such as `qwen-plus` or a full
model ref such as `qwen/qwen-plus`.
