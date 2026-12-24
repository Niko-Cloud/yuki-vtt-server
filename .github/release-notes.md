## Download

| Your computer | File |
|---|---|
| Windows | `YukiVTTServer_*_x64-setup.exe` (or the `.msi`) |
| macOS | `YukiVTTServer_*.dmg` |
| Linux | `.AppImage` (any distribution), `.deb` (Ubuntu, Debian) or `.rpm` (Fedora) |

The installers aren't code-signed yet, so your computer may warn the first time:

- **Windows:** "Windows protected your PC". Click **More info**, then **Run anyway**.
- **macOS:** "can't be opened". Right-click the app, choose **Open**, then **Open** again (or
  System Settings > Privacy & Security > **Open Anyway**).
- **Linux:** make the AppImage runnable (`chmod +x`) and start it.

## Check your download

`SHA256SUMS.txt` lists each file's checksum. Each file also has a signed record that GitHub
built it from this release's code; check one with the GitHub CLI:

```sh
gh attestation verify YukiVTTServer_0.1.0_x64-setup.exe --repo Niko-Cloud/yuki-vtt-server
```

## Privacy

The app connects only to the Yuki Char Maker website you pair it with and, while hosting, to
Cloudflare's tunnel so players can reach your tables. The README lists every connection it
makes.

## Changes
