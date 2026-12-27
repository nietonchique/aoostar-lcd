// SPDX-License-Identifier: MIT OR Apache-2.0
// SPDX-FileCopyrightText: Copyright (c) 2025 Markus Zehnder

use crate::{FakeSerialPort, ToRgb565, rgb888_to_rgb565};

use anyhow::{Context, anyhow, bail};
use bytes::{BufMut, BytesMut};
use log::{debug, error, info, warn};
use serialport::{ClearBuffer, SerialPort, SerialPortType};
use std::io::{self, Read, Write};
use std::thread::sleep;
use std::time::{Duration, Instant};

pub const DISPLAY_SIZE: (u32, u32) = (960, 376);
pub const FRAME_RGB565_BYTES: usize = DISPLAY_SIZE.0 as usize * DISPLAY_SIZE.1 as usize * 2;
const FRAME_RGBA_BYTES: usize = DISPLAY_SIZE.0 as usize * DISPLAY_SIZE.1 as usize * 4;

const SERIAL_RETRY: u8 = 3;
const UART_BAUDRATE: u32 = 1_500_000;

const USB_UART_VID: u16 = 0x416;
const USB_UART_PID: u16 = 0x90A1;

const IMG_CHUNK_SIZE: usize = 47;
const PACKET_SIZE: usize = HEADER.len() + 4 + IMG_CHUNK_SIZE;
pub const MAX_BATCH_CHUNKS: usize = FRAME_RGB565_BYTES.div_ceil(IMG_CHUNK_SIZE);

const INIT_POLL: Duration = Duration::from_millis(10);
const DRAIN_LIMIT: usize = 256;

static DISPLAY_OFF: [u8; 8] = [0xAA, 0x55, 0xAA, 0x55, 0x0A, 0x00, 0x00, 0x00];
static DISPLAY_ON: [u8; 8] = [0xAA, 0x55, 0xAA, 0x55, 0x0B, 0x00, 0x00, 0x00];

static HEADER_START: [u8; 16] = [
    0xAA, 0x55, 0xAA, 0x55, 0x05, 0x00, 0x00, 0x00, 0x04, 0x00, 0x0F, 0x2F, 0x00, 0x04, 0x0B, 0x00,
];
static HEADER_END: [u8; 8] = [0xAA, 0x55, 0xAA, 0x55, 0x06, 0x00, 0x00, 0x00];
static HEADER: [u8; 8] = [0xAA, 0x55, 0xAA, 0x55, 0x08, 0x00, 0x00, 0x00];

#[derive(Default)]
pub struct AooScreenBuilder {
    timeout: Option<Duration>,
    enable_cache: Option<bool>,
    no_init_check: Option<bool>,
    batch_chunks: Option<usize>,
}

#[allow(dead_code)]
impl AooScreenBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Set the amount of time to wait to receive data before timing out. Defaults to 1 sec.
    pub const fn timeout(&mut self, timeout: Duration) -> &mut Self {
        self.timeout = Some(timeout);
        self
    }

    /// Cache previous frame sent to display for future diff updates. Enabled by default.
    pub const fn enable_cache(&mut self, enable: bool) -> &mut Self {
        self.enable_cache = Some(enable);
        self
    }

    /// Disable LCD initialization check and only write data to the display. Defaults to false.
    pub const fn no_init_check(&mut self, no_check: bool) -> &mut Self {
        self.no_init_check = Some(no_check);
        self
    }

    /// Number of complete 59-byte data packets combined into one serial write. Defaults to 1.
    pub const fn batch_chunks(&mut self, count: usize) -> &mut Self {
        self.batch_chunks = Some(count);
        self
    }

    fn validated_batch_chunks(&self) -> anyhow::Result<usize> {
        let count = self.batch_chunks.unwrap_or(1);
        if count == 0 || count > MAX_BATCH_CHUNKS {
            bail!("batch_chunks must be between 1 and {MAX_BATCH_CHUNKS}, got {count}");
        }
        Ok(count)
    }

    /// Open the default AOOSTAR LCD USB UART device 416:90A1.
    pub fn open_default(self) -> anyhow::Result<AooScreen> {
        self.open_usb(USB_UART_VID, USB_UART_PID)
    }

    /// Simulate the LCD device. No real device or serial port is required.
    pub fn simulate(self) -> anyhow::Result<AooScreen> {
        let batch_chunks = self.validated_batch_chunks()?;
        Ok(AooScreen::from_port(
            Box::new(FakeSerialPort::new()),
            self.enable_cache.unwrap_or(true),
            self.no_init_check.unwrap_or(false),
            batch_chunks,
            self.timeout.unwrap_or(Duration::from_secs(1)),
        ))
    }

    /// Open the specified USB UART device id. Format: vid:pid
    pub fn open_usb_id(self, id: &str) -> anyhow::Result<AooScreen> {
        let (vid, pid) = id
            .split_once(':')
            .with_context(|| "Error parsing serial port ID. Expected `vid:pid` format.")?;
        self.open_usb(u16::from_str_radix(vid, 16)?, u16::from_str_radix(pid, 16)?)
    }

    /// Open the specified USB UART
    pub fn open_usb(self, vid: u16, pid: u16) -> anyhow::Result<AooScreen> {
        let serial_dev = find_usb_serial_port(vid, pid)?;
        self.open_device(&serial_dev)
    }

    /// Open the specified serial device
    pub fn open_device(self, device: &str) -> anyhow::Result<AooScreen> {
        let batch_chunks = self.validated_batch_chunks()?;
        let timeout = self.timeout.unwrap_or(Duration::from_secs(1));
        let port = serialport::new(device, UART_BAUDRATE)
            .timeout(timeout)
            .open()
            .with_context(|| format!("Error opening serial port: {device}"))?;

        info!(
            "Opened serial port {device}: baud={}, {}:{}:{}",
            port.baud_rate()?,
            port.data_bits()?,
            port.parity()?,
            port.stop_bits()?
        );

        Ok(AooScreen::from_port(
            port,
            self.enable_cache.unwrap_or(true),
            self.no_init_check.unwrap_or(false),
            batch_chunks,
            timeout,
        ))
    }
}

pub struct AooScreen {
    port: Option<Box<dyn SerialPort>>,
    enable_cache: bool,
    prev_frame: Option<BytesMut>,
    scratch_frame: BytesMut,
    packet_buf: BytesMut,
    batch_chunks: usize,
    no_init_check: bool,
    timeout: Duration,
}

#[allow(dead_code)]
impl AooScreen {
    fn from_port(
        port: Box<dyn SerialPort>,
        enable_cache: bool,
        no_init_check: bool,
        batch_chunks: usize,
        timeout: Duration,
    ) -> Self {
        Self {
            port: Some(port),
            enable_cache,
            prev_frame: None,
            scratch_frame: BytesMut::with_capacity(FRAME_RGB565_BYTES),
            packet_buf: BytesMut::with_capacity(PACKET_SIZE * batch_chunks),
            batch_chunks,
            no_init_check,
            timeout,
        }
    }

    pub fn init(&mut self) -> anyhow::Result<()> {
        let port = self
            .port
            .as_mut()
            .ok_or_else(|| anyhow!("LCD port not open"))?;

        // Discard any stale RX bytes before sending DISPLAY_ON so we only
        // accept a fresh 'A' acknowledgement.
        let _ = port.clear(ClearBuffer::Input);
        drain_available_rx(port.as_mut());

        self.send(&DISPLAY_ON)
            .with_context(|| "Error sending display on command")?;

        if self.no_init_check {
            warn!("Test mode: only writing to the display");
        } else {
            let timeout = self.timeout;
            let port = self
                .port
                .as_mut()
                .ok_or_else(|| anyhow!("LCD port not open"))?;
            let deadline = Instant::now() + timeout;
            let mut received = Vec::new();
            let mut chunk = [0u8; 64];
            let mut acked = false;

            while Instant::now() < deadline {
                let available = port
                    .bytes_to_read()
                    .with_context(|| "Failed to get available bytes from serial port")?;
                if available > 0 {
                    let want = (available as usize).min(chunk.len());
                    match port.read(&mut chunk[..want]) {
                        Ok(n) if n > 0 => {
                            let slice = &chunk[..n];
                            if slice.contains(&b'A') {
                                acked = true;
                                break;
                            }
                            if received.len() < DRAIN_LIMIT {
                                let room = DRAIN_LIMIT - received.len();
                                received.extend_from_slice(&slice[..n.min(room)]);
                            }
                            continue;
                        }
                        Ok(_) => {}
                        Err(err)
                            if matches!(
                                err.kind(),
                                io::ErrorKind::TimedOut
                                    | io::ErrorKind::WouldBlock
                                    | io::ErrorKind::Interrupted
                            ) => {}
                        Err(err) => {
                            return Err(err).with_context(|| "Failed to read from serial port");
                        }
                    }
                }
                let rem = deadline.saturating_duration_since(Instant::now());
                if rem.is_zero() {
                    break;
                }
                sleep(rem.min(INIT_POLL));
            }

            if !acked {
                if received.is_empty() {
                    return Err(anyhow!("Initialization failed, no response received"));
                }
                return Err(anyhow!(
                    "Initialization failed, received: {}",
                    String::from_utf8_lossy(&received)
                ));
            }
        }

        info!("Display initialized!");

        Ok(())
    }

    pub fn close(&mut self) {
        if self.port.is_some() {
            if let Err(e) = self.off() {
                warn!("Failed to close display: {e}");
            }
            self.port = None;
        }
    }

    pub fn on(&mut self) -> anyhow::Result<()> {
        self.send(&DISPLAY_ON)
            .with_context(|| "Failed to send display on")
    }

    pub fn off(&mut self) -> anyhow::Result<()> {
        self.send(&DISPLAY_OFF)
            .with_context(|| "Failed to send display off")
    }

    #[allow(clippy::needless_pass_by_value)] // `ToRgb565` is implemented for `&RgbImage`/`&RgbaImage`.
    pub fn send_image(&mut self, image: impl ToRgb565) -> anyhow::Result<()> {
        let img_rgb565 = image.to_rgb565_le();
        self.scratch_frame = img_rgb565;
        self.send_scratch_rgb565()
    }

    /// Encodes a tightly packed opaque `960x376` RGBA8888 buffer directly into
    /// RGB565 LE and transmits changed packets without intermediate RGB888 copies.
    pub fn send_rgba(&mut self, rgba: &[u8]) -> anyhow::Result<()> {
        if rgba.len() != FRAME_RGBA_BYTES {
            bail!(
                "invalid RGBA frame size: expected {FRAME_RGBA_BYTES} bytes, got {}",
                rgba.len()
            );
        }
        self.scratch_frame.clear();
        if self.scratch_frame.capacity() < FRAME_RGB565_BYTES {
            self.scratch_frame
                .reserve(FRAME_RGB565_BYTES - self.scratch_frame.capacity());
        }
        for &[r, g, b, _] in rgba.as_chunks::<4>().0 {
            self.scratch_frame.put_u16_le(rgb888_to_rgb565(r, g, b));
        }
        self.send_scratch_rgb565()
    }

    fn send_scratch_rgb565(&mut self) -> anyhow::Result<()> {
        if self.scratch_frame.len() != FRAME_RGB565_BYTES {
            bail!(
                "invalid RGB565 frame size: expected {FRAME_RGB565_BYTES} bytes, got {}",
                self.scratch_frame.len()
            );
        }
        debug!(
            "Start sending image (size {}) {} cache... ",
            self.scratch_frame.len(),
            if self.enable_cache && self.prev_frame.is_some() {
                "with"
            } else {
                "without"
            }
        );

        let start_time = Instant::now();
        let frame = std::mem::take(&mut self.scratch_frame);
        let result = self.send_image_packets(&frame);
        let sent_chunks = match result {
            Ok(sent_chunks) => sent_chunks,
            Err(err) => {
                // Keep allocation in scratch_frame and invalidate panel cache.
                self.scratch_frame = frame;
                self.clear_cache();
                return Err(err);
            }
        };

        if let Some(port) = self.port.as_mut() {
            drain_available_rx(port.as_mut());
        }

        if self.enable_cache {
            // Swap buffers without copying: old prev_frame becomes next scratch.
            if let Some(old_prev) = self.prev_frame.replace(frame) {
                self.scratch_frame = old_prev;
            }
        } else {
            self.scratch_frame = frame;
        }

        debug!(
            "Image sent: {}ms, {sent_chunks} chunks",
            start_time.elapsed().as_millis()
        );

        Ok(())
    }

    fn send_image_packets(&mut self, img_rgb565: &[u8]) -> anyhow::Result<usize> {
        self.send(&HEADER_START)
            .with_context(|| "Failed to send header start")?;

        let mut sent_chunks = 0;
        let mut batched = 0;
        let batch_limit = self.batch_chunks.max(1);
        let mut buf = std::mem::take(&mut self.packet_buf);
        buf.clear();

        let send_res = (|| -> anyhow::Result<usize> {
            for (idx, chunk) in img_rgb565.chunks(IMG_CHUNK_SIZE).enumerate() {
                let offset = idx * IMG_CHUNK_SIZE;

                if self.enable_cache
                    && let Some(cache) = self.prev_frame.as_ref()
                    && offset + chunk.len() <= cache.len()
                    && &cache[offset..offset + chunk.len()] == chunk
                {
                    continue;
                }

                buf.extend_from_slice(&HEADER);
                buf.put_u32_le(offset as u32);
                buf.extend_from_slice(chunk);
                batched += 1;
                sent_chunks += 1;

                if batched >= batch_limit {
                    self.send(&buf)
                        .with_context(|| format!("Failed to send image data chunk {idx}"))?;
                    buf.clear();
                    batched = 0;
                }
            }

            if !buf.is_empty() {
                self.send(&buf)
                    .with_context(|| "Failed to send trailing image data batch")?;
                buf.clear();
            }

            self.send(&HEADER_END)
                .with_context(|| "Failed to send header end")?;

            Ok(sent_chunks)
        })();

        self.packet_buf = buf;
        send_res
    }

    pub fn enable_cache(&mut self, enable: bool) {
        self.enable_cache = enable;
        if !enable {
            self.clear_cache();
        }
    }

    pub const fn is_cache_enabled(&self) -> bool {
        self.enable_cache
    }

    pub fn clear_cache(&mut self) {
        self.prev_frame = None;
    }

    fn send(&mut self, mut remaining: &[u8]) -> anyhow::Result<()> {
        let mut retry = 0;

        let port = self
            .port
            .as_mut()
            .ok_or_else(|| anyhow!("LCD port not open"))?;

        while !remaining.is_empty() {
            match port.write(remaining) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::WriteZero,
                        "failed to write whole buffer to display",
                    )
                    .into());
                }
                Ok(written) => {
                    remaining = &remaining[written..];
                    // Forward progress resets consecutive-error retry count.
                    retry = 0;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => {
                    if let Ok(queued) = port.bytes_to_write() {
                        debug!("Bytes queued to send: {queued}");
                    }
                    if retry < SERIAL_RETRY {
                        warn!("Failed to write to display, retrying remaining bytes! Error: {e}");
                        retry += 1;
                        continue;
                    }
                    error!("Failed to write to display: {e}");
                    return Err(e.into());
                }
            }
        }

        port.flush()?;
        Ok(())
    }
}

/// Non-blocking bounded drain of any already-buffered RX bytes. Empty RX is normal.
fn drain_available_rx(port: &mut dyn SerialPort) {
    let mut total = 0usize;
    let mut discard = [0u8; 64];
    while total < DRAIN_LIMIT {
        let Ok(avail) = port.bytes_to_read() else {
            break;
        };
        if avail == 0 {
            break;
        }
        let want = (avail as usize).min(discard.len()).min(DRAIN_LIMIT - total);
        match port.read(&mut discard[..want]) {
            Ok(0) | Err(_) => break,
            Ok(n) => total += n,
        }
    }
}

pub fn find_usb_serial_port(vid: u16, pid: u16) -> serialport::Result<String> {
    info!("Looking for USB serial port {vid:x}:{pid:x}");
    let ports = serialport::available_ports()?;
    for p in ports {
        debug!("Found serial port: {}", p.port_name);
        if let SerialPortType::UsbPort(info) = p.port_type
            && info.pid == pid
            && info.vid == vid
        {
            return Ok(p.port_name);
        }
    }

    Err(serialport::Error::new(
        serialport::ErrorKind::NoDevice,
        format!("USB serial port {vid:x}:{pid:x} not found"),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgb, RgbImage};
    use serialport::{DataBits, FlowControl, Parity, StopBits};
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    enum WriteStep {
        Short(usize),
        Zero,
        Err(io::ErrorKind),
    }

    #[derive(Default)]
    struct PortState {
        written: Vec<u8>,
        write_calls: usize,
        flushes: usize,
        rx: VecDeque<u8>,
        clear_inputs: usize,
    }

    struct ScriptedPort {
        steps: VecDeque<WriteStep>,
        state: Arc<Mutex<PortState>>,
    }

    impl ScriptedPort {
        fn new(steps: impl IntoIterator<Item = WriteStep>) -> (Self, Arc<Mutex<PortState>>) {
            let state = Arc::new(Mutex::new(PortState::default()));
            (
                Self {
                    steps: steps.into_iter().collect(),
                    state: Arc::clone(&state),
                },
                state,
            )
        }
    }

    impl Read for ScriptedPort {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let mut st = self.state.lock().unwrap();
            let n = buf.len().min(st.rx.len());
            for slot in &mut buf[..n] {
                *slot = st.rx.pop_front().unwrap();
            }
            Ok(n)
        }
    }

    impl Write for ScriptedPort {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let mut st = self.state.lock().unwrap();
            st.write_calls += 1;
            match self.steps.pop_front() {
                Some(WriteStep::Short(limit)) => {
                    let n = limit.min(buf.len());
                    st.written.extend_from_slice(&buf[..n]);
                    Ok(n)
                }
                Some(WriteStep::Zero) => Ok(0),
                Some(WriteStep::Err(kind)) => Err(io::Error::new(kind, "injected write error")),
                None => {
                    st.written.extend_from_slice(buf);
                    Ok(buf.len())
                }
            }
        }

        fn flush(&mut self) -> io::Result<()> {
            self.state.lock().unwrap().flushes += 1;
            Ok(())
        }
    }

    impl SerialPort for ScriptedPort {
        fn name(&self) -> Option<String> {
            Some("Scripted".into())
        }
        fn baud_rate(&self) -> serialport::Result<u32> {
            Ok(UART_BAUDRATE)
        }
        fn data_bits(&self) -> serialport::Result<DataBits> {
            Ok(DataBits::Eight)
        }
        fn flow_control(&self) -> serialport::Result<FlowControl> {
            Ok(FlowControl::None)
        }
        fn parity(&self) -> serialport::Result<Parity> {
            Ok(Parity::None)
        }
        fn stop_bits(&self) -> serialport::Result<StopBits> {
            Ok(StopBits::One)
        }
        fn timeout(&self) -> Duration {
            Duration::from_millis(200)
        }
        fn set_baud_rate(&mut self, _: u32) -> serialport::Result<()> {
            Ok(())
        }
        fn set_data_bits(&mut self, _: DataBits) -> serialport::Result<()> {
            Ok(())
        }
        fn set_flow_control(&mut self, _: FlowControl) -> serialport::Result<()> {
            Ok(())
        }
        fn set_parity(&mut self, _: Parity) -> serialport::Result<()> {
            Ok(())
        }
        fn set_stop_bits(&mut self, _: StopBits) -> serialport::Result<()> {
            Ok(())
        }
        fn set_timeout(&mut self, _: Duration) -> serialport::Result<()> {
            Ok(())
        }
        fn write_request_to_send(&mut self, _: bool) -> serialport::Result<()> {
            Ok(())
        }
        fn write_data_terminal_ready(&mut self, _: bool) -> serialport::Result<()> {
            Ok(())
        }
        fn read_clear_to_send(&mut self) -> serialport::Result<bool> {
            Ok(true)
        }
        fn read_data_set_ready(&mut self) -> serialport::Result<bool> {
            Ok(true)
        }
        fn read_ring_indicator(&mut self) -> serialport::Result<bool> {
            Ok(false)
        }
        fn read_carrier_detect(&mut self) -> serialport::Result<bool> {
            Ok(false)
        }
        fn bytes_to_read(&self) -> serialport::Result<u32> {
            Ok(self.state.lock().unwrap().rx.len() as u32)
        }
        fn bytes_to_write(&self) -> serialport::Result<u32> {
            Ok(0)
        }
        fn clear(&self, kind: ClearBuffer) -> serialport::Result<()> {
            if matches!(kind, ClearBuffer::Input | ClearBuffer::All) {
                let mut st = self.state.lock().unwrap();
                st.clear_inputs += 1;
                st.rx.clear();
            }
            Ok(())
        }
        fn try_clone(&self) -> serialport::Result<Box<dyn SerialPort>> {
            Err(serialport::Error::new(
                serialport::ErrorKind::Io(io::ErrorKind::Unsupported),
                "not supported",
            ))
        }
        fn set_break(&self) -> serialport::Result<()> {
            Ok(())
        }
        fn clear_break(&self) -> serialport::Result<()> {
            Ok(())
        }
    }

    fn screen_with_port(port: ScriptedPort, batch_chunks: usize) -> AooScreen {
        AooScreen::from_port(
            Box::new(port),
            true,
            true,
            batch_chunks,
            Duration::from_millis(100),
        )
    }

    #[test]
    fn simulated_screen_sends_and_caches_frames() {
        let mut builder = AooScreenBuilder::new();
        builder.no_init_check(true).enable_cache(true);
        let mut screen = builder.simulate().unwrap();
        screen.init().unwrap();

        let frame = RgbImage::from_pixel(DISPLAY_SIZE.0, DISPLAY_SIZE.1, Rgb([10, 20, 30]));
        screen.send_image(&frame).unwrap();
        assert!(screen.prev_frame.is_some());
        screen.send_image(&frame).unwrap();
        screen.clear_cache();
        assert!(screen.prev_frame.is_none());
        screen.off().unwrap();
    }

    #[test]
    fn rejects_invalid_batch_chunks_and_frame_dimensions_before_start() {
        let mut zero = AooScreenBuilder::new();
        zero.batch_chunks(0);
        assert!(zero.simulate().is_err());

        let mut too_many = AooScreenBuilder::new();
        too_many.batch_chunks(MAX_BATCH_CHUNKS + 1);
        assert!(too_many.simulate().is_err());

        let (port, state) = ScriptedPort::new([]);
        let mut screen = screen_with_port(port, 1);
        let tiny = RgbImage::from_pixel(4, 2, Rgb([1, 2, 3]));
        assert!(screen.send_image(&tiny).is_err());
        assert!(screen.send_rgba(&[0u8; 16]).is_err());
        assert_eq!(state.lock().unwrap().written, [] as [u8; 0]);
    }

    #[test]
    fn batch_1_and_16_produce_identical_wire_bytes_and_diff_correctly() {
        let frame_a = RgbImage::from_pixel(DISPLAY_SIZE.0, DISPLAY_SIZE.1, Rgb([10, 20, 30]));
        let mut frame_b = frame_a.clone();
        frame_b.put_pixel(100, 50, Rgb([200, 100, 50]));

        let (port1, state1) = ScriptedPort::new([]);
        let mut s1 = screen_with_port(port1, 1);
        s1.send_image(&frame_a).unwrap();
        let first_len = state1.lock().unwrap().written.len();
        assert_eq!(first_len, 16 + MAX_BATCH_CHUNKS * PACKET_SIZE + 8);
        assert_eq!(first_len, 906_264);

        // Identical second frame sends only START + END (0 data packets).
        let before_dup = state1.lock().unwrap().written.len();
        s1.send_image(&frame_a).unwrap();
        assert_eq!(state1.lock().unwrap().written.len() - before_dup, 16 + 8);

        // Single pixel change sends only affected packet(s).
        let before_diff = state1.lock().unwrap().written.len();
        s1.send_image(&frame_b).unwrap();
        let diff_bytes = state1.lock().unwrap().written.len() - before_diff;
        assert!(diff_bytes > 24 && diff_bytes <= 24 + 2 * PACKET_SIZE);

        // Clear cache forces full frame again.
        let before_full = state1.lock().unwrap().written.len();
        s1.clear_cache();
        s1.send_image(&frame_b).unwrap();
        assert_eq!(state1.lock().unwrap().written.len() - before_full, 906_264);

        // Batch 16 produces byte-for-byte identical stream with fewer writes/flushes.
        let (port16, state16) = ScriptedPort::new([]);
        let mut s16 = screen_with_port(port16, 16);
        s16.send_image(&frame_a).unwrap();
        s16.send_image(&frame_a).unwrap();
        s16.send_image(&frame_b).unwrap();
        s16.clear_cache();
        s16.send_image(&frame_b).unwrap();

        {
            let single = state1.lock().unwrap();
            let batched = state16.lock().unwrap();
            assert_eq!(single.written, batched.written);
            assert!(batched.write_calls < single.write_calls / 10);
            assert_eq!(batched.flushes, batched.write_calls);
        }

        // send_rgba produces byte-for-byte identical frame to send_image.
        let mut rgba = Vec::with_capacity(FRAME_RGBA_BYTES);
        for px in frame_a.pixels() {
            rgba.extend_from_slice(&[px.0[0], px.0[1], px.0[2], 255]);
        }
        let (port_rgba, state_rgba) = ScriptedPort::new([]);
        let mut s_rgba = screen_with_port(port_rgba, 16);
        s_rgba.send_rgba(&rgba).unwrap();
        assert_eq!(
            state_rgba.lock().unwrap().written,
            state1.lock().unwrap().written[..906_264]
        );
    }

    #[test]
    fn short_write_progress_resets_retry_and_write_zero_fails() {
        let (port, state) = ScriptedPort::new([
            WriteStep::Short(5),
            WriteStep::Err(io::ErrorKind::TimedOut),
            WriteStep::Err(io::ErrorKind::TimedOut),
            WriteStep::Err(io::ErrorKind::TimedOut),
            // Forward progress resets the consecutive error counter:
            WriteStep::Short(4),
            WriteStep::Err(io::ErrorKind::TimedOut),
            WriteStep::Err(io::ErrorKind::TimedOut),
            WriteStep::Err(io::ErrorKind::TimedOut),
            WriteStep::Err(io::ErrorKind::Interrupted),
        ]);
        let mut screen = screen_with_port(port, 1);
        let payload: Vec<u8> = (0u8..20).collect();

        screen.send(&payload).unwrap();
        assert_eq!(state.lock().unwrap().written, payload);

        let (port_z, _) = ScriptedPort::new([WriteStep::Zero]);
        let mut screen_z = screen_with_port(port_z, 1);
        assert!(screen_z.send(&payload).is_err());
    }

    #[test]
    fn init_clears_stale_rx_and_waits_for_fresh_ack() {
        let (port, state) = ScriptedPort::new([]);
        // Put stale 'A' before init: init must clear input first and time out
        // because no fresh 'A' arrives after DISPLAY_ON.
        state.lock().unwrap().rx.push_back(b'A');
        let mut screen =
            AooScreen::from_port(Box::new(port), true, false, 1, Duration::from_millis(60));
        assert!(screen.init().is_err());
        assert_eq!(state.lock().unwrap().clear_inputs, 1);
    }

    #[test]
    fn failed_send_image_invalidates_prev_frame() {
        // First full frame succeeds; second frame fails on the first changed chunk.
        let mut steps = Vec::new();
        for _ in 0..(MAX_BATCH_CHUNKS + 2) {
            steps.push(WriteStep::Short(usize::MAX));
        }
        // Second frame HEADER_START succeeds, then first data packet fails 4 times.
        steps.push(WriteStep::Short(usize::MAX));
        steps.push(WriteStep::Short(6));
        steps.push(WriteStep::Err(io::ErrorKind::TimedOut));
        steps.push(WriteStep::Err(io::ErrorKind::TimedOut));
        steps.push(WriteStep::Err(io::ErrorKind::TimedOut));
        steps.push(WriteStep::Err(io::ErrorKind::TimedOut));

        let (port, _state) = ScriptedPort::new(steps);
        let mut screen = screen_with_port(port, 1);

        let frame_a = RgbImage::from_pixel(DISPLAY_SIZE.0, DISPLAY_SIZE.1, Rgb([10, 20, 30]));
        let frame_b = RgbImage::from_pixel(DISPLAY_SIZE.0, DISPLAY_SIZE.1, Rgb([40, 50, 60]));

        screen.send_image(&frame_a).unwrap();
        assert!(screen.prev_frame.is_some());

        assert!(screen.send_image(&frame_b).is_err());
        assert!(screen.prev_frame.is_none());
    }
}
