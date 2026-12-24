//! Ogg Opus muxing (RFC 7845) for one mono stream of 20 ms packets.
//!
//! Every packet is one 20 ms frame, so packet `i` starts `i * 20` ms after
//! the first one. That makes cutting a file at a time a matter of counting
//! packets.

use std::io::{self, Cursor, Write};

use ogg::{PacketReader, PacketWriteEndInfo, PacketWriter};

use super::{FRAME_MS, SAMPLE_RATE};

/// Granule (48 kHz samples) per 20 ms packet.
const GRANULE_PER_PACKET: u64 = 48 * FRAME_MS;

/// Packets per Ogg page: half a second. A crash loses at most this much, and
/// the stream socket gets a frame this often.
pub const PACKETS_PER_PAGE: u64 = 25;

const VENDOR: &str = concat!("desktop ", env!("CARGO_PKG_VERSION"));

fn opus_head(pre_skip: u16) -> Vec<u8> {
    let mut h = Vec::with_capacity(19);
    h.extend_from_slice(b"OpusHead");
    h.push(1); // version
    h.push(1); // channels
    h.extend_from_slice(&pre_skip.to_le_bytes());
    h.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    h.extend_from_slice(&0i16.to_le_bytes()); // output gain
    h.push(0); // mapping family: mono
    h
}

fn opus_tags() -> Vec<u8> {
    let mut t = Vec::new();
    t.extend_from_slice(b"OpusTags");
    t.extend_from_slice(&(VENDOR.len() as u32).to_le_bytes());
    t.extend_from_slice(VENDOR.as_bytes());
    t.extend_from_slice(&0u32.to_le_bytes());
    t
}

/// A random stream serial.
pub fn new_serial() -> u32 {
    let mut b = [0u8; 4];
    // A fixed serial still makes a valid file; only chained streams need them distinct.
    let _ = getrandom::fill(&mut b);
    u32::from_le_bytes(b)
}

/// Writes one Ogg Opus bitstream. Holds the latest packet back so the last
/// one written can carry the end-of-stream flag.
pub struct OggOpusWriter<W: Write> {
    pw: PacketWriter<'static, W>,
    serial: u32,
    pre_skip: u16,
    /// Packets handed to the Ogg writer.
    written: u64,
    held: Option<Vec<u8>>,
}

impl<W: Write> OggOpusWriter<W> {
    /// Starts the bitstream: OpusHead and OpusTags, each on its own page.
    pub fn new(inner: W, serial: u32, pre_skip: u16) -> io::Result<Self> {
        let mut pw = PacketWriter::new(inner);
        pw.write_packet(opus_head(pre_skip), serial, PacketWriteEndInfo::EndPage, 0)?;
        pw.write_packet(opus_tags(), serial, PacketWriteEndInfo::EndPage, 0)?;
        Ok(OggOpusWriter {
            pw,
            serial,
            pre_skip,
            written: 0,
            held: None,
        })
    }

    /// Adds a packet. Returns true when a page went out to the writer.
    pub fn write(&mut self, packet: Vec<u8>) -> io::Result<bool> {
        let Some(prev) = self.held.replace(packet) else {
            return Ok(false);
        };
        let end_page = (self.written + 1).is_multiple_of(PACKETS_PER_PAGE);
        self.put(
            prev,
            if end_page {
                PacketWriteEndInfo::EndPage
            } else {
                PacketWriteEndInfo::NormalPacket
            },
        )?;
        Ok(end_page)
    }

    fn put(&mut self, packet: Vec<u8>, info: PacketWriteEndInfo) -> io::Result<()> {
        self.written += 1;
        let granule = u64::from(self.pre_skip) + self.written * GRANULE_PER_PACKET;
        self.pw.write_packet(packet, self.serial, info, granule)
    }

    /// Packets taken so far, the held one included.
    pub fn packets(&self) -> u64 {
        self.written + u64::from(self.held.is_some())
    }

    pub fn duration_ms(&self) -> u64 {
        self.packets() * FRAME_MS
    }

    pub fn get_mut(&mut self) -> &mut W {
        self.pw.inner_mut()
    }

    /// Ends the bitstream and returns the writer. With no packets the file
    /// has headers only.
    pub fn finish(mut self) -> io::Result<W> {
        if let Some(last) = self.held.take() {
            self.put(last, PacketWriteEndInfo::EndStream)?;
        }
        Ok(self.pw.into_inner())
    }
}

/// The audio packets of one Ogg Opus file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpusPackets {
    pub pre_skip: u16,
    pub packets: Vec<Vec<u8>>,
}

impl OpusPackets {
    pub fn duration_ms(&self) -> u64 {
        self.packets.len() as u64 * FRAME_MS
    }
}

/// Reads the packets of an Ogg Opus file. A file cut short by a crash reads
/// up to its last whole page. Errors only when the headers are not Opus.
pub fn read_packets(bytes: &[u8]) -> io::Result<OpusPackets> {
    let mut reader = PacketReader::new(Cursor::new(bytes));
    let bad = |what: &str| io::Error::new(io::ErrorKind::InvalidData, what.to_owned());
    let head = reader
        .read_packet()
        .ok()
        .flatten()
        .ok_or_else(|| bad("no OpusHead"))?;
    if head.data.len() < 19 || &head.data[..8] != b"OpusHead" {
        return Err(bad("not Ogg Opus"));
    }
    let pre_skip = u16::from_le_bytes([head.data[10], head.data[11]]);
    match reader.read_packet() {
        Ok(Some(tags)) if tags.data.starts_with(b"OpusTags") => {}
        _ => return Err(bad("no OpusTags")),
    }
    let mut packets = Vec::new();
    // A torn last page ends the read; everything before it is good audio.
    while let Ok(Some(p)) = reader.read_packet() {
        packets.push(p.data);
    }
    Ok(OpusPackets { pre_skip, packets })
}

/// A complete Ogg Opus file from packets.
pub fn mux(packets: &[Vec<u8>], pre_skip: u16) -> Vec<u8> {
    let write = || -> io::Result<Vec<u8>> {
        let mut w = OggOpusWriter::new(Vec::new(), new_serial(), pre_skip)?;
        for p in packets {
            w.write(p.clone())?;
        }
        w.finish()
    };
    // Writing to a Vec cannot fail.
    write().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::FRAME_SAMPLES;
    use crate::audio::encode::Encoder;

    fn tone(frames: usize) -> Vec<f32> {
        (0..frames * FRAME_SAMPLES)
            .map(|i| (i as f32 * 440.0 * std::f32::consts::TAU / SAMPLE_RATE as f32).sin() * 0.3)
            .collect()
    }

    fn encode(frames: usize) -> (u16, Vec<Vec<u8>>) {
        let mut enc = Encoder::new().unwrap();
        let mut out = Vec::new();
        enc.push(&tone(frames), |p| out.push(p)).unwrap();
        (enc.pre_skip(), out)
    }

    #[test]
    fn round_trips_packets_and_granules() {
        let (pre_skip, packets) = encode(60);
        assert_eq!(packets.len(), 60);
        let file = mux(&packets, pre_skip);
        let read = read_packets(&file).unwrap();
        assert_eq!(read.pre_skip, pre_skip);
        assert_eq!(read.packets, packets);
        assert_eq!(read.duration_ms(), 1200);

        // The last page carries end of stream and the final granule.
        let mut r = PacketReader::new(Cursor::new(&file[..]));
        let mut last = None;
        while let Some(p) = r.read_packet().unwrap() {
            last = Some(p);
        }
        let last = last.unwrap();
        assert!(last.last_in_stream());
        assert_eq!(last.absgp_page(), u64::from(pre_skip) + 60 * 960);
    }

    #[test]
    fn torn_file_reads_up_to_the_last_whole_page() {
        let (pre_skip, packets) = encode(60);
        let file = mux(&packets, pre_skip);
        let torn = &file[..file.len() - 10];
        let read = read_packets(torn).unwrap();
        assert!(
            read.packets.len() >= 25 && read.packets.len() < 60,
            "{}",
            read.packets.len()
        );
        assert_eq!(read.packets[..], packets[..read.packets.len()]);
        assert!(read_packets(b"not ogg at all").is_err());
    }

    #[test]
    fn pages_go_out_every_half_second() {
        let (pre_skip, packets) = encode(51);
        let mut w = OggOpusWriter::new(Vec::new(), 7, pre_skip).unwrap();
        let headers = w.get_mut().len();
        let mut flushes = 0;
        for p in packets {
            if w.write(p).unwrap() {
                flushes += 1;
            }
        }
        assert_eq!(flushes, 2);
        assert!(w.get_mut().len() > headers);
        assert_eq!(w.duration_ms(), 1020);
    }
}
