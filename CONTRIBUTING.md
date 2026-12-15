# Contributing to Margin Refresh

This fork focuses on Windows HUD rendering, animation
and audio responsiveness.

## Bug reports

Please include:

- Windows version and laptop model.
- Margin Refresh release version.
- Steps to reproduce the issue.
- Expected and actual behavior.
- Relevant log excerpts, with personal information removed.

Do not include access tokens, private settings or
unrelated personal information.

## Development

```powershell
git clone https://github.com/ginebrine-oss/margin_refresh.git
cd margin_refresh
cargo test --locked
cargo build --release --locked
```

Keep changes focused and preserve existing gesture
and settings compatibility where possible.

Hardware-related behavior should be tested on an
appropriate Windows device.

## Upstream

General Margin features and upstream documentation
are maintained at:

https://github.com/arxhr007/margin

Please distinguish upstream issues from changes
specific to this fork.

## License

Contributions are provided under the MIT License.

See [LICENSE](LICENSE) and
[CODE_OF_CONDUCT.md](CODE_OF_CONDUCT.md).
