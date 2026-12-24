# Changelog

An entry that starts with **No downgrade** adds something a device can come to depend on in the
modem path, such as support for a new module or card. A device that uses it must never run
firmware built against an older sensor-link: it would lose its modem, and with it the update
path. Applications should block such downgrades.

## Unreleased

- **No downgrade:** the Quectel driver detects the module at runtime (ADR-0002). A host
  with an SL modem slot now runs the `SL-modem-B-MUXPE mPCIe · EG915N` card next to the
  EC2x cards. A device with an SL modem slot must not downgrade to an older sensor-link:
  besides the new card, an EC2x where 3 Mbaud failed now stores 921600, which older
  firmware does not probe. Boards with a soldered EG915 (`DiscreteEg915`) are not affected.
  - `ModemVariant` is now `ModemPower`: the board's pins and sequence only. `MiniPcie` is
    now `SlModemSlot`, `Eg915` is now `DiscreteEg915`. The old names stay as deprecated
    aliases, so applications build unchanged.
  - After power-on the driver polls `AT` at the last rate, then 115200, 921600 and 3000000
    (one fixed set for every module), identifies the module with `ATI`, then switches to
    the fastest rate the module supports: EC2x 3 Mbaud, EG915N 921600. The new rate is
    stored with `AT&W` only after it answered `AT` and `ATI`. A rate that fails is
    skipped until the MCU restarts. An unknown module on a slot stays at 115200 with a
    warning. `Quectel::module()` returns the detected module.
  - `DiscreteEg915` behaves as `Eg915` did: it accepts any EG915 model and stays at
    115200 with nothing stored. `ModemPower::max_baudrate` is the host cap behind this.
  - `SlModemSlot` and `DiscreteEg915` keep the module supply off for at least 2 s, also
    right after MCU start. An EG915 powered on again at once did not answer.
  - Power-off retries `AT+QPOWD` once per second until accepted (an EC21 refuses it for
    about 9 s after `RDY`), waits 3 s after `POWERED DOWN` instead of 1 s, and cuts the
    supply after 65 s at most, or after 5 attempts without any reply.
  - Protocol: new `Error::UnsupportedModem`, returned for a module the host does not
    accept. Breaking for exhaustive matches on `Error`.

- Protocol: `DeviceInfoV3` has an optional `sim_iccid`. The Quectel driver reads it
  with `AT+QCCID`, so the server no longer depends on a manually entered SIM ID.
  Old servers ignore the field and old firmware omits it. Breaking: struct literals
  of `DeviceInfoV3` need the field, and `DeviceMetaDataProvider::device_info` takes
  it as an argument. `MqttClient::sim_iccid()` defaults to `None`.
- Bootloader: `validate_update` takes `installed_min_security`, the lowest security
  level at which the image in internal flash may boot. Breaking: new argument.
  Production bootloaders pass `SecurityLevel::Signed`. An installed image below it
  is then replaced by a valid update from external flash, or refused as
  `AppStatus::Bricked`. Pass `SecurityLevel::None` to keep booting unsigned images
  flashed with a probe. Signed installed images were already verified on every
  boot. The gap was images whose header claims `None` or `IntegrityOnly`.
  `apply_update` requires a signed image when it checks what it wrote.
- Protocol: new urgent `Event::FirmwareRejected(FirmwareRejectReason)` for a
  firmware image that failed validation: signature, integrity, device type,
  anti-downgrade (with the rejected version), security level, malformed header
  or truncated image. `FirmwareRejectReason` converts from `&ValidationError`.
  Like every event it goes through the persistent dispatch store, so it reaches
  the server after an outage. Breaking for exhaustive matches on `Event`.
- Protocol: new `Event::CellInfo(CellInfo)` carrying the serving cell (RAT, MCC,
  MNC, TAC, cell ID, optional RSRP), so the server can estimate the location.
  Breaking for exhaustive matches on `Event`. Servers built against an older
  protocol crate fail to parse this event and drop it.
- `MqttClient::cell_info()` returns the serving cell, default `None`. The Quectel
  driver reads it with `AT+QENG="servingcell"` (GSM, UMTS, LTE, LTE-M, NB-IoT).
- The network task sends `Signal::CellInfo` once per session, right after
  connecting, when the client knows the serving cell. Turn it into
  `Event::CellInfo` to report it. Breaking for exhaustive matches on `Signal`.
  Breaking for `NetworkClient` implementations: `cell_info()` has no default.
  Forward it to `MqttClient::cell_info()`, or return `None`.
- Fix: firmware download over the Quectel modem retries a slice up to 3 times
  instead of failing on the first slow `CONNECT` or broken read. The `CONNECT`
  timeout of a range request is 15 s (was 5 s). A failed read of the modem file
  no longer counts as the end of the slice, which silently dropped up to 16 KB of
  the image. The client sends `FWStatus::Failed` when a download fails or a chunk
  cannot be decoded. `FWStatus::Received` is no longer sent: since the download is
  streamed it went out after the first slice and suggested the download was done.
- The network task logs `logic::network::CONNECTED_MARKER` once the MQTT
  session is up, in place of "Network Connected", so provisioning can verify
  a device's connection over RTT.
- Dispatch barrier: `DispatchBarrier` lets another task ask the dispatch task to
  reply with `Signal::DispatchDrained` once everything it received so far has been
  stored, sent and confirmed by the network task. Breaking: `dispatch_task` takes
  a `&DispatchBarrier` argument.
- `DispatchStore::is_drained` reports whether every stored event and sensor data
  item has been confirmed. Breaking for `DispatchStore` implementations.
- `LatencyControlledSerializer::flush` forces buffered data out, one packet per
  call, without waiting for a timeout. Breaking for implementations.
- The network task sends `Signal::StatusSent` after publishing a status, carrying
  the new `NetworkStatus::confirmation_token`. Breaking for `NetworkStatus`
  implementations.
- Fix: the queue's read index no longer overflows when peeking sequence number
  `u32::MAX`.
- Fix: the dispatch task wakes when the network task confirms or aborts an
  upload, so an aborted upload is retried without waiting for new data. Adds
  `DispatchStore::wait_confirmation`, breaking for implementations.
- Fix: the Quectel MQTT will (ungraceful offline) is no longer retained. The
  stale retained will made the server log "Offline (ungraceful)" on every
  reconnect, even after a graceful offline.
- `Confirmable::map` transforms the inner data and keeps the confirm handle.
- Circular stores ignore blocks with a foreign layout (other object id or
  fragment size, e.g. left by older firmware) instead of reading them as data.
- `Circular::auto_format` decides per circular whether such a block is
  reformatted when the write pointer reaches it. Defaults to `true`, so writes
  no longer stop at a foreign block. Breaking: the `auto_format` argument of
  `initialize_writeable_circular_store` is removed. It was one flag shared by
  all circulars in a `Database`, set by whichever caller initialized last.

## 0.2.0 - 2026-09-04

- ADS124S08: added `RefConfig::rail_monitors` to disable the PGA rail monitors,
  which were hardcoded on. Still on by default. Breaking: `RefConfig` gained a
  field, so struct-literal construction needs updating.

## 0.1.0

- Initial version.
