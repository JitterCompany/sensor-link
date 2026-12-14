# Changelog

An entry that starts with **No downgrade** adds something a device can come to depend on in the
modem path, such as support for a new module or card. A device that uses it must never run
firmware built against an older sensor-link: it would lose its modem, and with it the update
path. Applications should block such downgrades.

## Unreleased

- GNSS (#43): the Quectel driver can search for a GNSS fix in every network session.
  It is off by default: `Quectel::enable_gnss(search_s)` turns it on, and only
  variants with `HAS_GNSS` (the EC2x on miniPCIe) support it. The network task starts
  the search right after connecting and polls `AT+QGPSLOC=2` every second, so the
  session stays open until a fix or until `search_s` has passed. The result goes to
  the orchestrator as `Signal::Gnss(GnssReport)`.
- Protocol: new `Event::Gnss(GnssReport)` with the search time and, if found, the fix
  (lat, lon, alt, HDOP, satellites). Breaking for exhaustive matches on `Event`.
  Servers built against an older protocol crate fail to parse this event and drop it.
- `MqttClient` and `NetworkClient` have `gnss_search_s()`, `gnss_start()`,
  `gnss_fix()` and `gnss_stop()`, with defaults that report no GNSS.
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
