use anyhow::{bail, ensure};
use modem_throughput_protocol::{
    pattern::{BLOCK, BLOCK_LEN},
    raw::{LAST, MORE},
    summary::Summary,
};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufStream};

use crate::{Meter, Server, Stream};

const REQUEST_LEN: u64 = 128;

pub async fn serve(server: &Server, io: impl Stream) -> anyhow::Result<()> {
    let mut io = BufStream::new(io);
    loop {
        let mut request = String::new();
        (&mut io).take(REQUEST_LEN).read_line(&mut request).await?;
        if request.is_empty() {
            return Ok(());
        }
        match request.trim_end().split_once(' ') {
            Some(("UP", run)) => {
                let summary = upload(&mut io).await?;
                println!("raw  {run:?} {summary}");
                server.add(run, summary);
                answer(&mut io, summary).await?;
            }
            Some(("DOWN", bytes)) => {
                download(&mut io, bytes.parse()?).await?;
            }
            Some(("STAT", run)) => {
                let summary = server.summary(run);
                answer(&mut io, summary).await?;
            }
            _ => bail!("unknown request {request:?}"),
        }
    }
}

async fn upload(io: &mut BufStream<impl Stream>) -> anyhow::Result<Summary> {
    let mut meter = Meter::default();
    let mut block = [0; BLOCK_LEN];
    loop {
        io.read_exact(&mut block).await?;
        meter.count(BLOCK_LEN, block[1..] == BLOCK[1..]);
        match block[0] {
            MORE => {}
            LAST => return Ok(meter.summary()),
            other => bail!("block starts with {other}"),
        }
    }
}

async fn download(io: &mut BufStream<impl Stream>, bytes: u32) -> anyhow::Result<()> {
    let mut left = bytes as usize;
    ensure!(left > 0, "empty download");
    while left > 0 {
        let part = left.min(BLOCK_LEN);
        io.write_all(&BLOCK[..part]).await?;
        left -= part;
    }
    io.flush().await?;
    Ok(())
}

async fn answer(io: &mut BufStream<impl Stream>, summary: Summary) -> anyhow::Result<()> {
    io.write_all(format!("{summary}\n").as_bytes()).await?;
    io.flush().await?;
    Ok(())
}
