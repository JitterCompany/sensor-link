//! Tests for the disconnect request of the network task

use core::{cell::RefCell, future::pending, time::Duration};
use std::collections::VecDeque;

use sensor_link_protocol::{TopicFromDevice, TopicPayloadSerialize, MAX_MESSAGE_LEN};
use tokio::{
    sync::Notify,
    time::{sleep, timeout, Instant},
};

use super::*;
use crate::{
    monotonic_time::Time,
    storage::common::{
        queue::{ConfirmChannel, Queue},
        stream_store::MAX_PEEKS,
    },
    utils::channels::{make_channel, Receiver},
};

const CONNECT_TIME: Duration = Duration::from_secs(10);

#[derive(Debug, Clone, Serialize)]
struct MockStatus;

impl TopicPayloadSerialize<MAX_MESSAGE_LEN> for MockStatus {}

impl NetworkStatus for MockStatus {
    fn set_signal_strength(&mut self, _dbm: i32) {}

    fn confirmation_token(&self) -> u64 {
        0
    }
}

struct MockProvider;

impl DeviceMetaDataProvider for MockProvider {
    type DeviceType = ();

    fn device_type(&self) {}

    fn bootloader_version(&self) -> &'static str {
        ""
    }

    fn git_rev() -> &'static str {
        ""
    }

    fn fw_version() -> &'static str {
        ""
    }

    fn hw_rev(&self) -> &'static str {
        ""
    }
}

struct MockUpload;

impl NetworkUploadItem<MockClient> for MockUpload {
    async fn send(&self, client: &mut MockClient) -> Result<(), Error<()>> {
        client.uploads += 1;
        client.upload_results.pop_front().unwrap_or(Ok(()))
    }
}

/// Each connect takes [`CONNECT_TIME`]. Results that are not scripted are `Ok`.
#[derive(Default)]
struct MockClient {
    connect_results: VecDeque<Result<(), Error<()>>>,
    upload_results: VecDeque<Result<(), Error<()>>>,
    connects: usize,
    uploads: usize,
    device_infos: usize,
}

impl NetworkClient for MockClient {
    type ClientError = ();
    type Topic = TopicFromDevice;
    type Signal = Signal;
    type Status = MockStatus;

    async fn connect(&mut self, _timestamp_ms: Milliseconds) -> Result<(), Error<()>> {
        self.connects += 1;
        sleep(CONNECT_TIME).await;
        self.connect_results.pop_front().unwrap_or(Ok(()))
    }

    async fn disconnect(&mut self) -> Result<(), Error<()>> {
        Ok(())
    }

    async fn await_response(&mut self, timeout_s: u32) -> Option<()> {
        sleep(Duration::from_secs(timeout_s.into())).await;
        None
    }

    async fn download_firmware_update(&mut self) -> Result<FirmwareDownloadStart, Error<()>> {
        Ok(FirmwareDownloadStart::Failed)
    }

    async fn send_sendable(
        &mut self,
        _sendable: &dyn Sendable<TopicFromDevice>,
    ) -> Result<(), Error<()>> {
        Ok(())
    }

    async fn handle_read<SignalTx: SendChannel<Signal>>(
        &mut self,
        _signal_queue: &mut SignalTx,
    ) -> ReadOutcome {
        ReadOutcome::Continue
    }

    async fn send_device_info<P>(&mut self, _provider: &P) -> Result<(), Error<()>>
    where
        P: DeviceMetaDataProvider,
        P::DeviceType: Serialize,
    {
        self.device_infos += 1;
        Ok(())
    }

    async fn send_status(&mut self, _status: &mut MockStatus) -> Result<(), Error<()>> {
        Ok(())
    }

    async fn cell_info(&mut self) -> Option<CellInfo> {
        None
    }
}

#[derive(Default)]
struct MockActions {
    pending: RefCell<VecDeque<NetworkAction<MockStatus>>>,
    changed: Notify,
}

impl MockActions {
    fn set(&self, action: NetworkAction<MockStatus>) {
        self.pending.borrow_mut().push_back(action);
        self.changed.notify_one();
    }

    fn pending(&self) -> Vec<&'static str> {
        self.pending.borrow().iter().map(|a| a.name()).collect()
    }
}

impl NetworkActionNotifyReader<MockStatus> for &MockActions {
    async fn next_action(&self) -> NetworkAction<MockStatus> {
        loop {
            if let Some(action) = self.try_next_action() {
                return action;
            }
            self.changed.notified().await;
        }
    }

    fn try_next_action(&self) -> Option<NetworkAction<MockStatus>> {
        self.pending.borrow_mut().pop_front()
    }

    async fn take_disconnect(&self) -> bool {
        let mut pending = self.pending.borrow_mut();
        let len = pending.len();
        pending.retain(|action| !matches!(action, NetworkAction::Disconnect));
        pending.len() < len
    }

    async fn wait_disconnect(&self) {
        while !self.take_disconnect().await {
            self.changed.notified().await;
        }
    }
}

#[derive(Default)]
struct MockUploads(VecDeque<Confirmable<MockUpload>>);

impl ReceiveChannel<Confirmable<MockUpload>> for MockUploads {
    type Error = ();

    async fn recv(&mut self) -> Result<Confirmable<MockUpload>, ()> {
        match self.0.pop_front() {
            Some(upload) => Ok(upload),
            None => pending().await,
        }
    }

    fn try_recv(&mut self) -> Result<Confirmable<MockUpload>, ()> {
        self.0.pop_front().ok_or(())
    }
}

impl DrainOnDisconnect<MockUpload> for MockUploads {
    fn try_recv_drain_only(&mut self) -> Option<Confirmable<MockUpload>> {
        None
    }
}

/// Runs the network task until it ends. Returns the signals it sent and how long it ran.
async fn run(
    client: &mut MockClient,
    actions: &MockActions,
    uploads: &mut MockUploads,
) -> (Vec<NetworkSignal>, Duration) {
    let (mut signal_tx, mut signal_rx) = make_channel::<Signal>(16);
    let start = Instant::now();
    timeout(
        Duration::from_secs(3600),
        network_task::<_, _, _, _, Time, _, _>(
            &mut signal_tx,
            client,
            actions,
            uploads,
            &mut MockProvider,
        ),
    )
    .await
    .expect("network task did not end");
    (network_signals(&mut signal_rx), start.elapsed())
}

fn network_signals(signal_rx: &mut Receiver<Signal>) -> Vec<NetworkSignal> {
    core::iter::from_fn(|| signal_rx.try_recv().ok())
        .filter_map(|signal| match signal {
            Signal::Network(signal) => Some(signal),
            _ => None,
        })
        .collect()
}

#[tokio::test(start_paused = true)]
async fn disconnect_before_first_connect() {
    let mut client = MockClient::default();
    let actions = MockActions::default();
    actions.set(NetworkAction::SendDeviceInfo);
    actions.set(NetworkAction::Disconnect);

    let (signals, _) = run(&mut client, &actions, &mut MockUploads::default()).await;

    assert!(
        matches!(
            signals[..],
            [NetworkSignal::Disconnected(DisconnectInfo::Final)]
        ),
        "{signals:?}"
    );
    assert_eq!(client.connects, 0);
    assert_eq!(actions.pending(), ["SendDeviceInfo"]);
}

#[tokio::test(start_paused = true)]
async fn disconnect_ends_retry_delay_early() {
    let mut client = MockClient {
        connect_results: [Err(Error::TimeOut)].into(),
        ..Default::default()
    };
    let actions = MockActions::default();
    let request_at = CONNECT_TIME + Duration::from_secs(1);

    let mut uploads = MockUploads::default();
    let ((signals, elapsed), ()) = tokio::join!(run(&mut client, &actions, &mut uploads), async {
        sleep(request_at).await;
        actions.set(NetworkAction::SendDeviceInfo);
        actions.set(NetworkAction::Disconnect);
    });

    assert!(
        matches!(
            signals[..],
            [
                NetworkSignal::ConnectFailed,
                NetworkSignal::Disconnected(DisconnectInfo::Final)
            ]
        ),
        "{signals:?}"
    );
    assert!(elapsed < request_at + Duration::from_secs(1), "{elapsed:?}");
    assert_eq!(client.connects, 1);
    assert_eq!(actions.pending(), ["SendDeviceInfo"]);
}

#[tokio::test(start_paused = true)]
async fn disconnect_during_failing_connect() {
    let mut client = MockClient {
        connect_results: [Err(Error::TimeOut)].into(),
        ..Default::default()
    };
    let actions = MockActions::default();

    let mut uploads = MockUploads::default();
    let ((signals, _), ()) = tokio::join!(run(&mut client, &actions, &mut uploads), async {
        sleep(CONNECT_TIME / 2).await;
        actions.set(NetworkAction::Disconnect);
    });

    assert!(
        matches!(
            signals[..],
            [NetworkSignal::Disconnected(DisconnectInfo::Final)]
        ),
        "{signals:?}"
    );
    assert_eq!(client.connects, 1);
}

/// Other actions neither end the retry delay nor get lost in it.
#[tokio::test(start_paused = true)]
async fn other_actions_wait_for_reconnect() {
    let mut client = MockClient {
        connect_results: [Err(Error::TimeOut)].into(),
        ..Default::default()
    };
    let actions = MockActions::default();

    let mut uploads = MockUploads::default();
    let ((_, elapsed), ()) = tokio::join!(run(&mut client, &actions, &mut uploads), async {
        sleep(CONNECT_TIME + Duration::from_secs(1)).await;
        actions.set(NetworkAction::SendDeviceInfo);
    });

    let retry_delay = Duration::from_secs(MIN_RETRY_DELAY_SEC.into());
    assert!(elapsed >= 2 * CONNECT_TIME + retry_delay, "{elapsed:?}");
    assert_eq!(client.connects, 2);
    assert_eq!(client.device_infos, 1);
}

/// An upload that failed is sent again after the reconnect, and only then confirmed.
#[tokio::test(start_paused = true)]
async fn failed_upload_is_retried_after_reconnect() {
    static CHANNEL: ConfirmChannel<MAX_PEEKS> = ConfirmChannel::new();
    let mut queue = Queue::new(&CHANNEL);
    queue.enqueue().unwrap();

    let mut client = MockClient {
        upload_results: [Err(Error::TimeOut)].into(),
        ..Default::default()
    };
    let upload = Confirmable::new(MockUpload, Some(queue.peek_next().unwrap()));
    let mut uploads = MockUploads([upload].into());

    run(&mut client, &MockActions::default(), &mut uploads).await;

    assert_eq!((client.connects, client.uploads), (2, 2));
    assert!(queue.is_drained());
}

/// A request that was already taken still counts when the connection breaks before the
/// drain is done. The store gets the unsent upload back.
#[tokio::test(start_paused = true)]
async fn no_reconnect_when_connection_breaks_while_draining() {
    static CHANNEL: ConfirmChannel<MAX_PEEKS> = ConfirmChannel::new();
    let mut queue = Queue::new(&CHANNEL);
    let seq_no = queue.enqueue().unwrap();

    let mut client = MockClient {
        upload_results: [Err(Error::TimeOut), Err(Error::TimeOut)].into(),
        ..Default::default()
    };
    let upload = Confirmable::new(MockUpload, Some(queue.peek_next().unwrap()));
    let mut uploads = MockUploads([upload].into());
    let actions = MockActions::default();

    // The first upload attempt breaks the connection. The request comes in while the
    // task connects again, so it is taken just before the second attempt.
    let ((signals, _), ()) = tokio::join!(run(&mut client, &actions, &mut uploads), async {
        sleep(CONNECT_TIME + Duration::from_secs(5)).await;
        actions.set(NetworkAction::Disconnect);
    });

    assert!(
        matches!(
            signals[..],
            [
                NetworkSignal::Connected,
                NetworkSignal::Disconnected(DisconnectInfo::Retry(_)),
                NetworkSignal::Connected,
                NetworkSignal::Disconnected(DisconnectInfo::Final)
            ]
        ),
        "{signals:?}"
    );
    assert_eq!((client.connects, client.uploads), (2, 2));
    assert_eq!(queue.peek_next().unwrap().seq_no(), seq_no);
}
