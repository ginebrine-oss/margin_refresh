# Code signing

Margin Custom currently distributes unsigned Windows
executables.

The upstream Margin project has its own SignPath
configuration and signing process. That configuration
does not apply to releases produced by this fork.

## Verify a release

Compare the downloaded archive against the SHA-256
checksum published alongside it.

```powershell
Get-FileHash .\margin-custom-windows-x64.zip -Algorithm SHA256
```

To inspect the executable signature:

```powershell
Get-AuthenticodeSignature .\margin.exe |
    Format-List Status, SignerCertificate
```

The checksum provides an integrity check, not an
independent proof of publisher identity.

Custom releases are published manually by the fork
maintainer.
