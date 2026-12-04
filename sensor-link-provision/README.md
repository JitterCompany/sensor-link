# sensor-link-provision

Desktop tool for provisioning sensor-link devices on a production PC. One
binary, no toolchain or vendor software: it flashes the bootloader, the
firmware and the per-device config (UID, client certificate, private key)
over a J-Link, signs each device certificate with the project CA held on a
YubiKey, checks the boot log over RTT, and keeps a CSV issuance log.

Everything project-specific comes from a `provision.toml` inside the firmware
release zip, so the same binary serves every sensor-link product.

## Operator quick start

1. Plug in the J-Link (REDFIT/SKEDD cable to the board) and the YubiKey.
   Power the board from its own supply; the probe does not power it.
2. Start `sensor-link-provision`, select the firmware release zip
   (`firmware-build-<run>.zip` from the project's *Firmware Release Build*
   workflow), pick the device variant, check the log path, enter the
   YubiKey PIV PIN, *Start session*. The log path is remembered per project
   once a session starts.
3. Per device: scan the UID barcode, scan the SIM barcode (ICCID), wait for
   the sound. Green OK = done; orange UNVERIFIED = flashed and logged but the
   boot log did not show the UID, or the device did not connect over MQTT
   (re-provision if it does not work); red FAIL = not provisioned, retry the
   same UID.
4. The *Checks* row turns optional checks on or off for the session: the
   SIM ICCID format check, and waiting for an MQTT connection before marking
   a device OK. Turn the MQTT check off when the SIMs are not active yet.
5. *End session* shows the counts and the project's reminder (for example,
   registering the SIM ICCIDs).

The session start checks the PIN once (three wrong PINs lock the PIV
applet), reads the CA certificate from the slot, and signs a throwaway test
certificate to prove the slot key matches the CA before any device is
touched.

## Installing

Download the build for your platform from the repository's
[Releases](../../releases) page:

- **macOS (Apple Silicon and Intel):** `sensor-link-provision-macos-universal.zip`
  — a zipped universal `sensor-link-provision.app`.
- **Windows (x86_64):** `sensor-link-provision-windows-x86_64.exe` — a bare
  executable.
- **Linux (x86_64):** `sensor-link-provision-linux-x86_64` — a bare binary.

Each platform has a CycloneDX SBOM next to it, for example
`sensor-link-provision-linux-x86_64.cdx.json`.

Releases are cut by pushing a `sensor-link-provision-v*` tag. Untagged builds
of every master commit are also available as *Provisioning tool* workflow
run artifacts.

### macOS

Unzip and move `sensor-link-provision.app` to Applications. The app is not
notarised, so the first launch is blocked by Gatekeeper:

1. Double-click the app. macOS refuses to open it:

   ![Gatekeeper block](assets/macos-security1.png)

   Click **Cancel** (do *not* move it to the Trash).

2. Open **System Settings -> Privacy & Security**, scroll to **Security**, and
   click **Open Anyway** next to the `sensor-link-provision` entry:

   ![Open Anyway in Privacy & Security](assets/macos-security2.png)

   Confirm with your password/Touch ID. The app opens, and macOS remembers the
   choice for future launches.

Command-line alternative (does the same thing without the dialogs):

```sh
xattr -dr com.apple.quarantine /Applications/sensor-link-provision.app
```

### Linux (Debian/Ubuntu)

```sh
sudo apt install pcscd libpcsclite1 libgtk-3-0 libasound2
sudo systemctl enable --now pcscd
# USB access to the J-Link without root:
sudo curl -o /etc/udev/rules.d/69-probe-rs.rules https://probe.rs/files/69-probe-rs.rules
sudo udevadm control --reload && sudo udevadm trigger
sudo usermod -aG plugdev $USER   # log out and in again
```

### Windows

Put the `.exe` anywhere and run it. It is not code-signed, so the first
launch shows "Windows protected your PC": click **More info**, then
**Run anyway**.

- **J-Link:** the tool talks to the probe over WinUSB directly and does not
  work with SEGGER's default driver; the setup screen says so if the probe is
  bound to the wrong driver. Switch the probe to WinUSB once, on any PC that
  has the [J-Link software](https://www.segger.com/downloads/jlink/): open
  *J-Link Configurator*, right-click the probe -> *Configure*, and pick
  **WinUSB** under *USB Driver*. The setting is stored in the probe itself, so
  from then on Windows binds its built-in WinUSB driver on every PC, with no
  SEGGER software needed there. If the option is greyed out (old probe or
  firmware), use [Zadig](https://zadig.akeo.ie/) on each Windows PC instead.
  Details in the
  [probe-rs probe setup guide](https://probe.rs/docs/getting-started/probe-setup/)
  under "SEGGER J-Link". SEGGER's own tools still work with the WinUSB driver.
- **YubiKey:** works with the built-in Smart Card service; nothing to install.
  Not over Remote Desktop, though: an RDP session only sees smart cards
  redirected from the client, and a YubiKey plugged into the remote PC fails
  with "PC/SC error: An internal error has been detected". Either plug the
  YubiKey into the client machine and enable smart card redirection in the
  RDP client (*Local Resources -> More -> Smart cards*), or use the console
  (physically, or via a console-mirroring tool such as Quick Assist).
- The `--selftest-sign` / `--flash-test` command-line checks print nothing on
  Windows in release builds (the executable is a GUI program without a
  console); use a debug build (`cargo build`) for those.

## The profile: `provision.toml`

Ship this file in the release zip next to the bootloader and firmware ELFs
(they must be ELF files; `.bin`/`.b64`/`.cdx.json` siblings are ignored,
except the signed image a variant names with `signed`).

```toml
version = 2                  # provision.toml schema version; 2 for `signed`

[project]
name = "Acme Heat Meter"

# One entry per flashable variant; the operator picks one per session.
[[variants]]
name = "Heat meter"
device_type = 0              # wire byte of the firmware's DeviceType
firmware = "heatmeter-v*"    # glob on file names in the zip
signed = "heatmeter-v*.b64"  # optional: signed image of the same build, written at
                             # the ELF's load address instead of the ELF itself

[artifacts]
bootloader = "bootloader-*"

[target]
chip = "STM32L4R5ZITx"       # probe-rs target name
swd_speed_khz = 4000         # optional, default 4000
config_flash_start = 0x081FE000
config_flash_end = 0x08200000
rtt_address = 0x2009FF00     # fixed RTT control block address
boot_banner = "# Starting"   # optional; UID must appear after the last banner
rtt_timeout_s = 10           # optional

[identity]
uid_min = 5                  # accepted UID length range; a scan outside it
uid_max = 9                  # warns (with override), capped at the firmware limit
cert_subject = { OU = "Devices", O = "Acme", C = "NL" }
cert_validity_days = 9650
ca_piv_slot = "R1"           # retired slot R1..R20, or hex 82..95

[checks]                     # optional; defaults shown, toggled per session
iccid = true                 # warn on an ICCID that is not 19/20 digits + Luhn
mqtt = false                 # wait for the MQTT connected marker after boot
mqtt_marker = "sensor-link: mqtt connected"  # logged by sensor-link-firmware
mqtt_timeout_s = 60          # counted from the UID showing up

[session]                    # optional
default_log = "~/acme-provisioning/issuance.csv"
exit_note = "Register each provisioned device in the tracking sheet."
```

Device certificates get subject `<cert_subject>, CN=<UID>`, a random
16-byte serial, `basicConstraints CA:FALSE`, `keyUsage
digitalSignature,nonRepudiation`, `extendedKeyUsage clientAuth` and an
`authorityKeyIdentifier`, signed with ecdsa-with-SHA256. The device key pair
is ECDSA P-256, generated in memory and never written to disk.

## CA on the YubiKey

The CA private key lives in a PIV retired slot (`ca_piv_slot`); the CA
certificate should be imported into the same slot so the tool can read it.
If the slot holds no certificate, the setup screen accepts a CA certificate
PEM file instead. [YUBIKEY_SETUP.md](YUBIKEY_SETUP.md) is the full one-time
procedure (hardening, key import, verification).

## Issuance log

CSV, one row per provisioned device, written before the RTT check:

```
datetime_utc,uid,sim_icc,cert_serial,cert_sha256
```

Re-provisioning a UID already in the log asks for confirmation and appends a
new row. Failed devices are not logged.

## Testing without a YubiKey

A development CA from files replaces the YubiKey; the GUI shows an orange
"DEVELOPMENT CA" banner on both screens and asks for no PIN. Only available
from the command line so it cannot be picked by accident in production:

```sh
openssl ecparam -name prime256v1 -genkey -noout -out dev_ca.key
openssl req -x509 -new -key dev_ca.key -sha256 -days 3650 -subj "/O=Dev/CN=dev_ca" -out dev_ca.pem
sensor-link-provision --dev-ca-key dev_ca.key --dev-ca-cert dev_ca.pem
```

Devices provisioned this way only connect to a broker that trusts `dev_ca.pem`.

## Trying the GUI without hardware

`sensor-link-provision --demo` opens a simulated session: no probe, YubiKey
or firmware zip, and nothing is written to a log. A UID containing `FAIL`
makes a step fail (Retry succeeds), `NOBOOT` fails the boot check and
`NOMQTT` fails the MQTT check.

## Command-line checks

For bring-up without the GUI:

```sh
# Sign and verify a test certificate with the YubiKey CA (asks for the PIN)
sensor-link-provision --selftest-sign --zip firmware-build-31.zip
# Flash a board with a throwaway identity and print the RTT boot log
# Re-check an already provisioned board: boot check, then the MQTT check.
# --flash first updates bootloader and firmware, the config region stays.
sensor-link-provision --verify --zip firmware-build-31.zip --uid ABC123DEF --flash
# Same, with a device certificate from a development CA, so the board can
# connect to a broker that trusts it
sensor-link-provision --flash-test --zip firmware-build-31.zip --uid TEST00001 \
  --dev-ca-key dev_ca.key --dev-ca-cert dev_ca.pem
```

## Building

```sh
cargo build --release -p sensor-link-provision
```

Linux build dependencies: `libudev-dev libpcsclite-dev libasound2-dev
libgtk-3-dev pkg-config`. Windows needs the MSVC toolchain (Visual Studio
Build Tools with the Windows SDK) for the linker and `rc.exe`, which embeds
the icon. macOS needs nothing beyond Xcode's command-line tools; the release
workflow builds a universal binary by adding the `x86_64-apple-darwin` target
and merging the two builds with `lipo`.
