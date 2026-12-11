# ADR-0002: Quectel driver: detect the module, describe the host

## Status
**Current Status**: Accepted

**Date**: 2026-11-27, updated 2026-12-10 with the measurements from #69

## Context
The SL modem interface spec (sensor-link-hardware, `docs/interfaces/sl-modem.md`) defines a
modem slot. Any card that meets the spec can sit in a host's slot. Today there are EC21 and EC25
cards (profile A). A new card has an EG915N module (profile B). Other boards have a module soldered
on, with no slot.

This ADR is the plan for #69 (the EG915N card in the driver) and #70 (power-off).

The driver picks the module at compile time with `ModemVariant`:

- `MiniPcie` expects an EC2x: model prefix `ec2`, 3 Mbaud, stored with `AT&W`. An EG915N card in
  the slot fails the model check after `AT+IPR`.
- `Eg915` drives PWRKEY and RESET and reads STATUS. It fits a board with a soldered module. On a
  slot it breaks the spec: the host must never drive PWRKEY, and a `~PERST` pulse turns the
  card's module off.
- `ModemVariant` mixes two things: how the board powers the module (pins, sequence), and what the
  module is (baud rate, timing).

The modules differ in:

| | EC21, EC25 | EG915N |
|---|---|---|
| Baud rate at boot | 115200 | 115200 |
| Fastest baud rate | 3000000 | 921600 (EG91xN AT manual), kept after `AT&W` (#69). Some documents name 1 Mbaud, which failed on a test host. |
| Wait after `POWERED DOWN` | none required by the AT commands manual (v1.3 and v2.2): cut after STATUS low or the URC. The driver waits 1 s. Measured: about 2.5 s of activity after the URC. | 3 s after STATUS low and the URC (AT commands manual v1.5) |
| Power-on to `RDY` | 10.7 s (EC21-E, measured) | 7.6 s after the PWRKEY press (#69) |
| `AT+QPOWD` after `RDY` | refused with `ERROR` for about 9 s | accepted at once (#69) |
| `POWERED DOWN` to STATUS low | about 2.5 s of current after the URC | 2.5 s (#69) |

Quectel's AT commands manual for the EG91xN series (v1.5, `AT+QPOWD`) says: after `AT+QPOWD`,
send no other AT command. The module outputs `POWERED DOWN` and sets STATUS low. Wait 3 s after
both before cutting the supply. Cut it anyway if `POWERED DOWN` has not arrived within 65 s.

On an EC21-E card, current stayed raised for about 2.5 s after the URC, in four runs. The card
then restarted by itself, about 9 s after the URC, because it holds PWRKEY low. `AT+QPOWD=1` was
refused with `ERROR` until about 9 s after `RDY`, so the driver retries it. An accepted `AT+QPOWD`
was answered after 358 to 480 ms, more than the 300 ms "Maximum Response Time" in the manuals. The hardware design
guides warn about the restart: PWRKEY must be high after `AT+QPOWD`, or the module turns on again.

### Terms
- **Card, host, profile, extension:** as in the SL modem spec. A profile is the electrical contract
  (A, B, ...).
- **Module:** the Quectel part, on a card or on a board. The driver reads it with `ATI`, as the
  SL modem spec says.
- **Module parameters:** what the driver needs to know per module: baud rates, timings,
  capabilities. They belong to the module, not to the card.

## Decision
Split `ModemVariant` in two:

- **`ModemPower`** (board side): the pins and their sequence. `is_powered`, `power_on`,
  `power_off`. No module facts.
- **`Module`** (an enum: `Ec21`, `Ec25`, `Eg915n`, `Eg915`, `Other`) with **`ModuleParams`**, a const table
  inside the library. Applications do not set module parameters.

Two `ModemPower` types:

- **`SlModemSlot<EN, PERST>`**: a host with an SL modem slot, `VIO` at 3.3 V, so profiles A and B.
  It implements the spec core: it releases `~PERST` together with `VCC_3V3`, never pulses it, and
  keeps `VCC_3V3` off for at least 2 s.
- **`DiscreteEg915<EN, PWRKEY, RESET, STATUS>`**: the current `Eg915`, for a board with the module
  soldered on. It also keeps the supply off for at least 2 s: an EG915N powered on again at once
  did not answer (#69).

Each power type sets which modules it accepts. `SlModemSlot` accepts every module the library
supports. `DiscreteEg915` accepts the EG915 family only. The accepted set comes from the power
type (`ModemPower::accepted`), so a later `.modules(&[..])` to narrow it (for example for type
approval) only adds a field and a method. It is not implemented until a product needs it.

On every power-on the driver:

1. Probes `AT` at the last baud rate that worked, then at 115200, 921600 and 3000000, until the
   module answers or the boot timeout ends. It does not wait for `RDY`: that comes at the
   module's stored rate, which the driver may not know after an MCU restart.
2. Sends `ATI` and maps the model line (`EC21-E`, `EG915N`, ...) to a `Module`.
   - Not in the accepted set: `Error::UnsupportedModem`.
   - `Other` on a slot: warn, and run fallback parameters: 115200, no `AT+IPR`, the longest
     waits of all known modules. The AT commands the driver uses are common to Quectel LTE
     modules, so the device most likely comes online. It can then report the model and receive
     the update that adds the module. Refusing would leave it offline with no update path.
3. Switches to the fastest rate of the fixed set that the module supports and that has not
   failed: `AT+IPR`, then proof with `AT` and `ATI` at the new rate, and only then `AT&W`.

Baud rates are one fixed set for every module and host: 115200, 921600 and 3000000, as the SL
modem spec lists them. A module only states its fastest rate. A fixed set keeps probing to three
attempts. This is option B of #69: the fast rate is stored, so the next boot starts at it.

- A rate that fails its proof is skipped until the MCU restarts. The module still has its old rate
  stored, because `AT&W` only follows the proof, so the next power cycle finds it there.
- If a module does not keep a stored rate, the probe finds it at 115200 and it switches again: one
  `AT+IPR` per boot. The EG915N does keep it (#69).
- A power type can cap the rate (`ModemPower::max_baudrate`). `DiscreteEg915` caps at 115200
  and stores nothing, so boards with a soldered EG915 keep the old behaviour and can still
  downgrade. It also accepts every EG915 model (`Module::Eg915` for the ones that are not an
  EG915N), as the old `Eg915` did.

The boot timeout (20 s) and the wait after `POWERED DOWN` (3 s) are the same for every module:
the longest of the known modules. So they need no module, and `ModuleParams` holds only the
fastest baud rate for now. `Quectel::module()` returns the detected module for logs
and telemetry.

To power off, the driver:

1. Sends `AT+QPOWD=1`. On `ERROR` or no reply it sends it again, once per second, and sends no
   other AT command in between. After 5 attempts in a row with no reply at all, the module has
   stopped talking, and the driver cuts the supply.
2. Waits for `POWERED DOWN`, then 3 s more, then cuts the supply.
3. Cuts the supply anyway 65 s after the first `AT+QPOWD=1`, with or without `OK` or the URC.
   The 65 s is Quectel's limit for the EG91xN; the EC2x manual gives 60 s for leaving the
   network.

The host describes itself through `SlModemSlot`, in the spec's terms. Extensions are added later as
builder methods that take the pin, e.g. `.pps(pin)`. A host with `VIO` other than 3.3 V must read
`CARD_ID` before power-on. That constructor comes with the `CARD_ID` reader, not before.

`Quectel::new` keeps its signature. `MiniPcie` becomes a deprecated alias of `SlModemSlot` and
`Eg915` of `DiscreteEg915`, so existing applications build unchanged.

## Consequences
- A 3.3 V slot host runs the EG915N card after a sensor-link update, with no code change.
- The wait after `POWERED DOWN` is 3 s for every module, so EC2x hosts also wait 2 s longer. The
  extra cost is about 0.3 J per power cycle, small next to a boot and attach.
- Power-on on a slot host can take a few extra AT probes, until a baud rate answers.
- A device with a new card must never downgrade to firmware that does not support that card's
  module. It would lose its modem, and with it the update path. The CHANGELOG entry that adds a
  module says so.
- The same holds for a slot device whose module stored a rate that older firmware does not
  probe: 921600 on an EC2x where 3000000 failed its proof.
- The factory tester can share `Module` and the `ATI` mapping with the driver.
- Verified on an EG915N in #69: 921600 works and is kept with `AT&W`, `AT+QPOWD` is accepted
  right after `RDY`, `RDY` comes about 7.6 s after the PWRKEY press. The first commands after a
  rate change can be lost, so the driver retries `AT` there. Still open: the `AT+QENG` reply on a
  registered network.
- The factory tester must probe the same three rates, so it also finds a card that a host has
  already switched to 921600.

### Not decided here
From #70: the hard power cut on an MCU reset (problem 3) and the worst-case disconnect time
(problem 5). A planned reboot has to power the modem off first. On an EC2x card it must also cut
the supply within about 9 s of `POWERED DOWN`, before the card restarts the module.

## Alternatives Considered
- **Module as a type parameter.** Rejected. A board whose module differs per hardware revision
  needs two driver instances. The flash saved is small, because the AT, MQTT and TLS code is
  shared.
- **A list of modules in `Config`.** Rejected. It mixes network and hardware settings, and which
  modules work follows from the host, not from a list.
- **One firmware build per card.** Rejected. Swapping a card in the field then needs a different
  firmware.
- **Reuse `Eg915` for the slot.** Rejected. It drives PWRKEY and a reset pin, which the slot spec
  forbids.
