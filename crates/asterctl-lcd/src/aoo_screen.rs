// SPDX-License-Identifier: MIT OR Apache-2.0
// SPDX-FileCopyrightText: Copyright (c) 2025 Markus Zehnder

use crate::FakeSerialPort;
use crate::ToRgb565;

use anyhow::{Context, anyhow};
use bytes::{BufMut, BytesMut};
use log::{debug, error, info, warn};
use serialport::{SerialPort, SerialPortType};
use std::io::{self, Read, Write};
use std::thread::sleep;
use std::time::{Duration, Instant};

pub const DISPLAY_SIZE: (u32, u32) = (960, 376);

const SERIAL_RETRY: u8 = 3;
const UART_BAUDRATE: u32 = 1_500_000;

const USB_UART_VID: u16 = 0x416;
const USB_UART_PID: u16 = 0x90A1;

const IMG_CHUNK_SIZE: usize = 47;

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

    /// Open the default AOOSTAR LCD USB UART device 416:90A1.
    pub fn open_default(self) -> anyhow::Result<AooScreen> {
        self.open_usb(USB_UART_VID, USB_UART_PID)
    }

    /// Simulate the LCD device. No real device or serial port is required.
    pub fn simulate(self) -> anyhow::Result<AooScreen> {
        Ok(AooScreen {
            port: Some(Box::new(FakeSerialPort::new())),
            enable_cache: self.enable_cache.unwrap_or(true),
            prev_frame: None,
            no_init_check: self.no_init_check.unwrap_or(false),
        })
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
        let port = serialport::new(device, UART_BAUDRATE)
            .timeout(self.timeout.unwrap_or(Duration::from_secs(1)))
            .open()
            .with_context(|| format!("Error opening serial port: {device}"))?;

        info!(
            "Opened serial port {device}: baud={}, {}:{}:{}",
            port.baud_rate()?,
            port.data_bits()?,
            port.parity()?,
            port.stop_bits()?
        );

        Ok(AooScreen {
            port: Some(port),
            enable_cache: self.enable_cache.unwrap_or(true),
            prev_frame: None,
            no_init_check: self.no_init_check.unwrap_or(false),
        })
    }
}

pub struct AooScreen {
    port: Option<Box<dyn SerialPort>>,
    enable_cache: bool,
    prev_frame: Option<BytesMut>,
    no_init_check: bool,
}

#[allow(dead_code)]
impl AooScreen {
    pub fn init(&mut self) -> anyhow::Result<()> {
        let port = self
            .port
            .as_mut()
            .ok_or_else(|| anyhow!("LCD port not open"))?;

        port.write_all(&DISPLAY_ON)
            .with_context(|| "Error sending display on command")?;

        if self.no_init_check {
            warn!("Test mode: only writing to the display");
        } else {
            // quick and dirty response check as in the original app
            sleep(Duration::from_secs(1));

            let available = port
                .bytes_to_read()
                .with_context(|| "Failed to get available bytes from serial port")?;
            if available == 0 {
                return Err(anyhow!("Initialization failed, no response received"));
            }
            let mut serial_buf: Vec<u8> = vec![0; available as usize];
            let read = port
                .read(serial_buf.as_mut_slice())
                .with_context(|| "Failed to read from serial port")?;
            let received = &serial_buf[..read];
            let marker = b'A';
            if !received.contains(&marker) {
                return Err(anyhow!(
                    "Initialization failed, received: {}",
                    String::from_utf8_lossy(received)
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
        debug!(
            "Start sending image (size {}) {} cache... ",
            img_rgb565.len(),
            if self.enable_cache && self.prev_frame.is_some() {
                "with"
            } else {
                "without"
            }
        );

        let start_time = Instant::now();
        let sent_chunks = match self.send_image_packets(&img_rgb565) {
            Ok(sent_chunks) => sent_chunks,
            Err(err) => {
                // Partial writes leave the panel framebuffer in an unknown state.
                self.clear_cache();
                return Err(err);
            }
        };

        if self.enable_cache {
            self.prev_frame.replace(img_rgb565);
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

        let mut buf = BytesMut::with_capacity(HEADER.len() + 4 + IMG_CHUNK_SIZE);
        let mut sent_chunks = 0;
        for (idx, chunk) in img_rgb565.chunks(IMG_CHUNK_SIZE).enumerate() {
            let offset = idx * IMG_CHUNK_SIZE;

            if self.enable_cache
                && let Some(cache) = self.prev_frame.as_ref()
                && offset + chunk.len() <= cache.len()
                && &cache[offset..offset + chunk.len()] == chunk
            {
                // Block is unchanged from the previous frame; skip sending
                continue;
            }

            buf.clear();
            buf.extend(&HEADER);
            buf.put_u32_le(offset as u32);
            buf.extend(chunk);

            self.send(&buf)
                .with_context(|| format!("Failed to send image data chunk {idx}"))?;
            sent_chunks += 1;
        }

        self.send(&HEADER_END)
            .with_context(|| "Failed to send header end")?;

        Ok(sent_chunks)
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

    #[test]
    fn simulated_screen_sends_and_caches_frames() {
        let mut builder = AooScreenBuilder::new();
        builder.no_init_check(true).enable_cache(true);
        let mut screen = builder.simulate().unwrap();
        screen.init().unwrap();

        let frame = RgbImage::from_pixel(4, 2, Rgb([10, 20, 30]));
        screen.send_image(&frame).unwrap();
        assert!(screen.prev_frame.is_some());
        // Second identical frame exercises the diff cache (including short tail chunk).
        screen.send_image(&frame).unwrap();
        screen.clear_cache();
        assert!(screen.prev_frame.is_none());
        screen.off().unwrap();
    }

    use serialport::{ClearBuffer, DataBits, FlowControl, Parity, StopBits};
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    enum WriteStep {
        Short(usize),
        Err(io::ErrorKind),
    }

    struct ScriptedPort {
        steps: VecDeque<WriteStep>,
        written: Arc<Mutex<Vec<u8>>>,
    }

    impl ScriptedPort {
        fn new(steps: impl IntoIterator<Item = WriteStep>) -> (Self, Arc<Mutex<Vec<u8>>>) {
            let written = Arc::new(Mutex::new(Vec::new()));
            (
                Self {
                    steps: steps.into_iter().collect(),
                    written: Arc::clone(&written),
                },
                written,
            )
        }
    }

    impl Read for ScriptedPort {
        fn read(&mut self, _buf: &mut [u8]) -> io::Result<usize> {
            Ok(0)
        }
    }

    impl Write for ScriptedPort {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            match self.steps.pop_front() {
                Some(WriteStep::Short(limit)) => {
                    let n = limit.min(buf.len());
                    self.written.lock().unwrap().extend_from_slice(&buf[..n]);
                    Ok(n)
                }
                Some(WriteStep::Err(kind)) => Err(io::Error::new(kind, "injected write error")),
                None => {
                    self.written.lock().unwrap().extend_from_slice(buf);
                    Ok(buf.len())
                }
            }
        }

        fn flush(&mut self) -> io::Result<()> {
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
            Duration::from_secs(1)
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
            Ok(0)
        }
        fn bytes_to_write(&self) -> serialport::Result<u32> {
            Ok(0)
        }
        fn clear(&self, _: ClearBuffer) -> serialport::Result<()> {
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

    fn screen_with_port(port: ScriptedPort) -> AooScreen {
        AooScreen {
            port: Some(Box::new(port)),
            enable_cache: true,
            prev_frame: None,
            no_init_check: true,
        }
    }

    #[test]
    fn short_write_then_error_resumes_from_unconfirmed_byte() {
        let (port, written) = ScriptedPort::new([
            WriteStep::Short(5),
            WriteStep::Err(io::ErrorKind::TimedOut),
            WriteStep::Short(4),
            WriteStep::Err(io::ErrorKind::Interrupted),
        ]);
        let mut screen = screen_with_port(port);
        let payload: Vec<u8> = (0u8..20).collect();

        screen.send(&payload).unwrap();
        assert_eq!(*written.lock().unwrap(), payload);
    }

    #[test]
    fn failed_send_image_invalidates_prev_frame() {
        // First frame (HEADER_START + 1 chunk + HEADER_END = 3 writes) succeeds.
        // Second frame: HEADER_START succeeds, chunk gets short write + 4 consecutive
        // errors (exhausting SERIAL_RETRY = 3) -> send_image errors and clears prev_frame.
        let (port, _written) = ScriptedPort::new([
            WriteStep::Short(usize::MAX),
            WriteStep::Short(usize::MAX),
            WriteStep::Short(usize::MAX),
            WriteStep::Short(usize::MAX),
            WriteStep::Short(6),
            WriteStep::Err(io::ErrorKind::TimedOut),
            WriteStep::Err(io::ErrorKind::TimedOut),
            WriteStep::Err(io::ErrorKind::TimedOut),
            WriteStep::Err(io::ErrorKind::TimedOut),
        ]);
        let mut screen = screen_with_port(port);

        let frame_a = RgbImage::from_pixel(4, 2, Rgb([10, 20, 30]));
        let frame_b = RgbImage::from_pixel(4, 2, Rgb([40, 50, 60]));

        screen.send_image(&frame_a).unwrap();
        assert!(screen.prev_frame.is_some());

        assert!(screen.send_image(&frame_b).is_err());
        assert!(screen.prev_frame.is_none());
    }
}
