- Time sync: after every status the client publishes `f/{uid}/time_req` and the server
  echoes it on `time`. The latency bound is the measured round trip instead of an assumed
  2 s, see ADR-0003. Unrequested `time` messages are ignored, so the firmware needs a
  server with `sensor-link-mqtt` from this release: deploy the server first. An older
  server gives no time sync. Breaking: `ClientEvent::TimestampReceived` carries `t_local`
  and the `NetworkTime` with its bound.
- Protocol: new `TopicFromDevice::TimeRequest` and an optional `Timestamp::request`.
  Older firmware ignores the field. Breaking for exhaustive matches on `TopicFromDevice`,
  and struct literals of `Timestamp` need the field: use `Timestamp::unrequested`.
