use std::{
    convert::Infallible,
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};

use bytes::Bytes;
use http_body_util::{BodyExt, Either, Full};
use hyper::{
    Method, Request, Response, StatusCode,
    body::{Body, Frame, Incoming},
    server::conn::http1,
    service::service_fn,
};
use hyper_util::rt::TokioIo;
use modem_throughput_protocol::{
    pattern::{self, BLOCK, BLOCK_LEN},
    summary::Summary,
};

use crate::{Meter, Server, Stream};

type Answer = Response<Either<Full<Bytes>, Download>>;

pub async fn serve(server: Arc<Server>, io: impl Stream) -> anyhow::Result<()> {
    let service = service_fn(move |request| {
        let server = server.clone();
        async move { Ok::<_, Infallible>(answer(&server, request).await) }
    });
    http1::Builder::new()
        .serve_connection(TokioIo::new(io), service)
        .await?;
    Ok(())
}

async fn answer(server: &Server, request: Request<Incoming>) -> Answer {
    let path = request.uri().path().to_owned();
    if let (&Method::POST, Some(run)) = (request.method(), path.strip_prefix("/upload/")) {
        let run = run.to_owned();
        return match upload(request.into_body()).await {
            Ok(summary) => {
                println!("http {run:?} {summary}");
                server.add(&run, summary);
                text(StatusCode::OK, format!("{summary}\n"))
            }
            Err(error) => text(StatusCode::BAD_REQUEST, format!("{error}\n")),
        };
    }
    let bytes = path
        .strip_prefix("/download/")
        .and_then(|bytes| bytes.parse::<u32>().ok());
    match (request.method(), bytes) {
        (&Method::GET, Some(bytes)) => Response::builder()
            .header("content-length", bytes)
            .body(Either::Right(Download { left: bytes }))
            .expect("the head is valid"),
        _ => text(StatusCode::NOT_FOUND, "POST /upload/<run>\n".to_owned()),
    }
}

fn text(status: StatusCode, text: String) -> Answer {
    let mut response = Response::new(Either::Left(Full::from(text)));
    *response.status_mut() = status;
    response
}

/// The body is the pattern, repeated.
async fn upload(mut body: Incoming) -> hyper::Result<Summary> {
    let mut meter = Meter::default();
    let mut offset = 0;
    while let Some(frame) = body.frame().await {
        let Ok(data) = frame?.into_data() else {
            continue;
        };
        let expected = pattern::bytes().skip(offset % BLOCK_LEN).take(data.len());
        meter.count(data.len(), data.iter().copied().eq(expected));
        offset += data.len();
    }
    Ok(meter.summary())
}

/// The pattern, repeated until all bytes are sent
struct Download {
    left: u32,
}

impl Body for Download {
    type Data = Bytes;
    type Error = Infallible;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
        let part = BLOCK_LEN.min(self.left as usize);
        if part == 0 {
            return Poll::Ready(None);
        }
        self.left -= part as u32;
        Poll::Ready(Some(Ok(Frame::data(Bytes::from_static(&BLOCK[..part])))))
    }
}
