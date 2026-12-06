use image::codecs::jpeg::JpegEncoder;
use image::{DynamicImage, GrayImage, RgbImage};
use rusb::{Context, DeviceHandle, UsbContext};
use std::env;
use std::fs::File;
use std::io::{self, Write};
use std::path::Path;
use std::time::Duration;

const VID: u16 = 0x04DD;
const PID: u16 = 0x9390;
const INTERFACE_SCANNER: u8 = 0;
const EP_OUT: u8 = 0x02;
const EP_IN: u8 = 0x82;

const AJAX_CMD_MAGIC: &[u8; 8] = b"#AJAX123";
const AJAX_STATUS_MAGIC: &[u8; 4] = b"AJAX";
const STATUS_END_OF_PAGE: u32 = 3;

const OP_RESERVE_UNIT: u16 = 0x0016;
const OP_RELEASE_UNIT: u16 = 0x0017;
const OP_SWITCH_PC_SCAN: u16 = 0x0018;
const OP_RELEASE_PC_SCAN: u16 = 0x0019;
const OP_SCAN: u16 = 0x001B;
const OP_SEND_SCAN_WINDOW: u16 = 0x0024;
const OP_SEND_GAMMA_TABLE: u16 = 0x0025;
const OP_READ_IMAGE: u16 = 0x1000;

const A4_W_MM: f64 = 210.0;
const A4_H_MM: f64 = 297.0;
const MAX_W_300: u32 = 2560;
const MAX_H_300: u32 = 3508;

const USB_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScanMode {
    Color,
    Gray,
    Lineart,
}

impl ScanMode {
    fn hw_mode(self) -> u16 {
        match self {
            ScanMode::Color => 5,
            ScanMode::Gray | ScanMode::Lineart => 4,
        }
    }

    fn bytes_per_pixel(self) -> usize {
        match self {
            ScanMode::Color => 3,
            ScanMode::Gray | ScanMode::Lineart => 1,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            ScanMode::Color => "color",
            ScanMode::Gray => "gray",
            ScanMode::Lineart => "lineart",
        }
    }
}

#[derive(Debug)]
struct Config {
    output: String,
    dpi: u16,
    mode: ScanMode,
    gamma: f64,
    rotate: u16,
    threshold: u8,
    jpeg_quality: u8,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            output: String::new(),
            dpi: 300,
            mode: ScanMode::Color,
            gamma: 2.2,
            rotate: 0,
            threshold: 128,
            jpeg_quality: 90,
        }
    }
}

fn print_usage() {
    eprintln!(
        "Usage: al1035-scan <output> [options]\n\
         \n\
         Output formats: .png, .jpg/.jpeg, .pdf, .tif/.tiff, .ppm/.pgm\n\
         \n\
         Options:\n\
           --dpi <300|600>              Optical resolution in DPI (default: 300)\n\
           --mode <color|gray|lineart>  Scan mode (default: color)\n\
           --gamma <float>              Gamma correction (default: 2.2)\n\
           --rotate <0|90|180|270>      Rotate clockwise in degrees (default: 0)\n\
           --threshold <0..255>         Binarization threshold for lineart (default: 128)\n\
           --jpeg-quality <1..100>      JPEG quality for .jpg/.pdf output (default: 90)\n\
           -h, --help                   Show this help"
    );
}

fn parse_args() -> Result<Option<Config>, String> {
    let args: Vec<String> = env::args().skip(1).collect();
    if args.is_empty() {
        print_usage();
        return Ok(None);
    }

    let mut cfg = Config::default();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-h" | "--help" => {
                print_usage();
                return Ok(None);
            }
            "--dpi" => {
                i += 1;
                let v = args.get(i).ok_or("--dpi requires a value")?;
                cfg.dpi = v.parse::<u16>().map_err(|_| format!("Invalid --dpi: {v}"))?;
                if cfg.dpi != 300 && cfg.dpi != 600 {
                    return Err("Supported --dpi values are 300 or 600".to_string());
                }
            }
            "--mode" => {
                i += 1;
                let v = args.get(i).ok_or("--mode requires a value")?;
                cfg.mode = match v.to_ascii_lowercase().as_str() {
                    "color" | "rgb" => ScanMode::Color,
                    "gray" | "grey" | "grayscale" => ScanMode::Gray,
                    "lineart" | "bw" | "mono" => ScanMode::Lineart,
                    _ => return Err(format!("Unsupported --mode: {v} (expected color|gray|lineart)")),
                };
            }
            "--gamma" => {
                i += 1;
                let v = args.get(i).ok_or("--gamma requires a value")?;
                cfg.gamma = v.parse::<f64>().map_err(|_| format!("Invalid --gamma: {v}"))?;
                if !(cfg.gamma.is_finite() && cfg.gamma > 0.0) {
                    return Err("--gamma must be a positive number".to_string());
                }
            }
            "--rotate" => {
                i += 1;
                let v = args.get(i).ok_or("--rotate requires a value")?;
                cfg.rotate = v.parse::<u16>().map_err(|_| format!("Invalid --rotate: {v}"))?;
                if !matches!(cfg.rotate, 0 | 90 | 180 | 270) {
                    return Err("--rotate must be 0, 90, 180, or 270".to_string());
                }
            }
            "--threshold" => {
                i += 1;
                let v = args.get(i).ok_or("--threshold requires a value")?;
                cfg.threshold = v.parse::<u8>().map_err(|_| format!("Invalid --threshold: {v}"))?;
            }
            "--jpeg-quality" => {
                i += 1;
                let v = args.get(i).ok_or("--jpeg-quality requires a value")?;
                cfg.jpeg_quality = v
                    .parse::<u8>()
                    .map_err(|_| format!("Invalid --jpeg-quality: {v}"))?
                    .clamp(1, 100);
            }
            other if other.starts_with('-') => {
                return Err(format!("Unknown option: {other}"));
            }
            pos => {
                if cfg.output.is_empty() {
                    cfg.output = pos.to_string();
                } else {
                    return Err(format!("Unexpected positional argument: {pos}"));
                }
            }
        }
        i += 1;
    }

    if cfg.output.is_empty() {
        return Err("Missing output file path".to_string());
    }
    Ok(Some(cfg))
}

fn build_ajax_cmd(opcode: u16, class: u16, data_size: u64, check_code: u32) -> [u8; 64] {
    let mut pkt = [0u8; 64];
    pkt[0..8].copy_from_slice(AJAX_CMD_MAGIC);
    pkt[8..16].copy_from_slice(&data_size.to_le_bytes());
    pkt[16..20].copy_from_slice(&check_code.to_le_bytes());
    pkt[20..22].copy_from_slice(&opcode.to_le_bytes());
    pkt[22..24].copy_from_slice(&class.to_le_bytes());
    pkt
}

fn parse_ajax_status(buf: &[u8]) -> Result<(u32, u64, u32), String> {
    if buf.len() != 32 || &buf[0..4] != AJAX_STATUS_MAGIC {
        return Err(format!("Invalid AJAX status packet ({} bytes)", buf.len()));
    }
    let status = u32::from_le_bytes(buf[4..8].try_into().unwrap());
    let data_size = u64::from_le_bytes(buf[8..16].try_into().unwrap());
    let check_code = u32::from_le_bytes(buf[16..20].try_into().unwrap());
    Ok((status, data_size, check_code))
}

fn build_scan_window(dpi: u16, width: u32, height: u32, hw_mode: u16) -> [u8; 64] {
    let mut win = [0u8; 64];
    win[0..2].copy_from_slice(&dpi.to_le_bytes()); // XRes
    win[2..4].copy_from_slice(&dpi.to_le_bytes()); // YRes
    win[4..8].copy_from_slice(&0u32.to_le_bytes()); // XOffset
    win[8..12].copy_from_slice(&0u32.to_le_bytes()); // YOffset
    win[12..16].copy_from_slice(&width.to_le_bytes()); // Width (16-px aligned)
    win[16..20].copy_from_slice(&height.to_le_bytes()); // Length
    win[20..24].copy_from_slice(&0u32.to_le_bytes()); // PaperLength (0 = flatbed)
    win[24..26].copy_from_slice(&0u16.to_le_bytes()); // ImageSource (0 = flatbed)
    win[26..28].copy_from_slice(&hw_mode.to_le_bytes()); // ImageMode (4 = gray, 5 = color)
    win[28..30].copy_from_slice(&0u16.to_le_bytes()); // Flags
    win
}

fn build_gamma_table(gamma: f64) -> [u8; 512] {
    let mut tbl = [0u8; 512];
    for i in 0..256usize {
        let v = (((i as f64) / 255.0).powf(1.0 / gamma) * 255.0 + 0.5)
            .clamp(0.0, 255.0) as u16;
        tbl[i * 2..i * 2 + 2].copy_from_slice(&v.to_le_bytes());
    }
    tbl
}

struct AjaxScanner {
    handle: DeviceHandle<Context>,
    seq: u32,
}

impl AjaxScanner {
    fn open() -> Result<Self, String> {
        let ctx = Context::new().map_err(|e| format!("libusb init failed: {e}"))?;
        let handle = ctx
            .open_device_with_vid_pid(VID, PID)
            .ok_or("Sharp AL-1035 (04dd:9390) not found or permission denied")?;
        handle
            .claim_interface(INTERFACE_SCANNER)
            .map_err(|e| format!("Failed to claim scanner USB interface 0: {e}"))?;
        Ok(Self {
            handle,
            seq: 0x10000,
        })
    }

    fn bulk_write(&self, data: &[u8]) -> Result<(), String> {
        let mut offset = 0;
        while offset < data.len() {
            let n = self
                .handle
                .write_bulk(EP_OUT, &data[offset..], USB_TIMEOUT)
                .map_err(|e| format!("USB bulk write failed: {e}"))?;
            if n == 0 {
                return Err("USB bulk write transferred 0 bytes".to_string());
            }
            offset += n;
        }
        Ok(())
    }

    fn bulk_read_exact(&self, len: usize) -> Result<Vec<u8>, String> {
        let mut out = Vec::with_capacity(len);
        let mut chunk = vec![0u8; len.min(65536)];
        while out.len() < len {
            let want = (len - out.len()).min(chunk.len());
            let n = self
                .handle
                .read_bulk(EP_IN, &mut chunk[..want], USB_TIMEOUT)
                .map_err(|e| format!("USB bulk read failed: {e}"))?;
            if n == 0 {
                return Err("Unexpected 0-byte USB bulk read".to_string());
            }
            out.extend_from_slice(&chunk[..n]);
        }
        Ok(out)
    }

    fn cmd(
        &mut self,
        opcode: u16,
        class: u16,
        data_size: u64,
        write_data: Option<&[u8]>,
    ) -> Result<(u32, Vec<u8>, u32), String> {
        self.seq = self.seq.wrapping_add(1);
        let cc = self.seq;
        let pkt = build_ajax_cmd(opcode, class, data_size, cc);
        self.bulk_write(&pkt)?;

        let status_buf = self.bulk_read_exact(32)?;
        let (status, rsize, rcc) = parse_ajax_status(&status_buf)?;
        if rcc != cc {
            return Err(format!(
                "AJAX check code mismatch: got 0x{rcc:08x}, expected 0x{cc:08x}"
            ));
        }

        let mut data = Vec::new();
        let mut data_status = 0u32;
        if rsize > 0 {
            if (opcode & 0x1000) != 0 {
                data = self.bulk_read_exact(rsize as usize)?;
            } else {
                let payload = write_data.ok_or("Missing write payload for AJAX command")?;
                if payload.len() as u64 != rsize {
                    return Err(format!(
                        "Payload size mismatch: device requested {rsize}, have {}",
                        payload.len()
                    ));
                }
                self.bulk_write(payload)?;
            }
            let dstat_buf = self.bulk_read_exact(32)?;
            let (ds, _, _) = parse_ajax_status(&dstat_buf)?;
            data_status = ds;
        }
        Ok((status, data, data_status))
    }

    fn scan_flatbed(&mut self, cfg: &Config) -> Result<DynamicImage, String> {
        let scale = (cfg.dpi / 300) as u32;
        let width = ((A4_W_MM / 25.4 * cfg.dpi as f64).round() as u32)
            .min(MAX_W_300 * scale)
            & !15; // Hardware requires 16-pixel width alignment
        let height = ((A4_H_MM / 25.4 * cfg.dpi as f64).round() as u32).min(MAX_H_300 * scale);

        let win = build_scan_window(cfg.dpi, width, height, cfg.mode.hw_mode());
        let gamma = build_gamma_table(cfg.gamma);

        self.cmd(OP_SWITCH_PC_SCAN, 0, 0, None)?;

        let scan_result = (|| -> Result<Vec<u8>, String> {
            self.cmd(OP_SEND_SCAN_WINDOW, 0, 64, Some(&win))?;
            for ch in 0..4u16 {
                self.cmd(OP_SEND_GAMMA_TABLE, ch, 512, Some(&gamma))?;
            }
            self.cmd(OP_RESERVE_UNIT, 0, 0, None)?;

            let read_res = (|| -> Result<Vec<u8>, String> {
                self.cmd(OP_SCAN, 0, 0, None)?;

                let row_bytes = width as usize * cfg.mode.bytes_per_pixel();
                let expected = row_bytes * height as usize;
                let mut img = Vec::with_capacity(expected);

                while img.len() < expected {
                    let req = (row_bytes * 8).min(expected - img.len()) as u64;
                    let (st, chunk, dst) = self.cmd(OP_READ_IMAGE, 0, req, None)?;
                    let got = chunk.len();
                    img.extend_from_slice(&chunk);
                    if st == STATUS_END_OF_PAGE || dst == STATUS_END_OF_PAGE || got == 0 {
                        break;
                    }
                }
                Ok(img)
            })();

            let _ = self.cmd(OP_RELEASE_UNIT, 0, 0, None);
            read_res
        })();

        let _ = self.cmd(OP_RELEASE_PC_SCAN, 0, 0, None);
        let raw = scan_result?;

        let row_bytes = width as usize * cfg.mode.bytes_per_pixel();
        let rows = (raw.len() / row_bytes) as u32;
        if rows == 0 {
            return Err("Scanner returned 0 image rows".to_string());
        }
        let trimmed = raw[..rows as usize * row_bytes].to_vec();

        let img = match cfg.mode {
            ScanMode::Color => {
                let rgb = RgbImage::from_raw(width, rows, trimmed)
                    .ok_or("Failed to construct RGB image buffer")?;
                DynamicImage::ImageRgb8(rgb)
            }
            ScanMode::Gray => {
                let gray = GrayImage::from_raw(width, rows, trimmed)
                    .ok_or("Failed to construct Gray image buffer")?;
                DynamicImage::ImageLuma8(gray)
            }
            ScanMode::Lineart => {
                let bin: Vec<u8> = trimmed
                    .into_iter()
                    .map(|p| if p >= cfg.threshold { 255 } else { 0 })
                    .collect();
                let gray = GrayImage::from_raw(width, rows, bin)
                    .ok_or("Failed to construct Lineart image buffer")?;
                DynamicImage::ImageLuma8(gray)
            }
        };

        Ok(match cfg.rotate {
            90 => img.rotate90(),
            180 => img.rotate180(),
            270 => img.rotate270(),
            _ => img,
        })
    }
}

impl Drop for AjaxScanner {
    fn drop(&mut self) {
        let _ = self.handle.release_interface(INTERFACE_SCANNER);
    }
}

fn wrap_jpeg_as_pdf(
    jpeg: &[u8],
    width_px: u32,
    height_px: u32,
    dpi: u16,
    is_gray: bool,
) -> Vec<u8> {
    let w_pt = (width_px as f64) * 72.0 / (dpi as f64);
    let h_pt = (height_px as f64) * 72.0 / (dpi as f64);
    let cs = if is_gray { "/DeviceGray" } else { "/DeviceRGB" };

    let content = format!("q\n{w_pt:.2} 0 0 {h_pt:.2} 0 0 cm\n/Im0 Do\nQ\n");
    let mut pdf = Vec::with_capacity(jpeg.len() + 1024);
    pdf.extend_from_slice(b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n");

    let mut offsets = Vec::with_capacity(5);

    offsets.push(pdf.len());
    pdf.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");

    offsets.push(pdf.len());
    pdf.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n");

    offsets.push(pdf.len());
    write!(
        pdf,
        "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w_pt:.2} {h_pt:.2}] \
         /Resources << /XObject << /Im0 4 0 R >> >> /Contents 5 0 R >>\nendobj\n"
    )
    .unwrap();

    offsets.push(pdf.len());
    write!(
        pdf,
        "4 0 obj\n<< /Type /XObject /Subtype /Image /Width {width_px} /Height {height_px} \
         /ColorSpace {cs} /BitsPerComponent 8 /Filter /DCTDecode /Length {} >>\nstream\n",
        jpeg.len()
    )
    .unwrap();
    pdf.extend_from_slice(jpeg);
    pdf.extend_from_slice(b"\nendstream\nendobj\n");

    offsets.push(pdf.len());
    write!(
        pdf,
        "5 0 obj\n<< /Length {} >>\nstream\n{content}endstream\nendobj\n",
        content.len()
    )
    .unwrap();

    let xref_pos = pdf.len();
    writeln!(pdf, "xref\n0 {}", offsets.len() + 1).unwrap();
    pdf.extend_from_slice(b"0000000000 65535 f \n");
    for off in &offsets {
        writeln!(pdf, "{off:010} 00000 n ").unwrap();
    }
    write!(
        pdf,
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_pos}\n%%EOF\n",
        offsets.len() + 1
    )
    .unwrap();
    pdf
}

fn save_output(img: &DynamicImage, cfg: &Config) -> Result<(), String> {
    let path = Path::new(&cfg.output);
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();

    if ext == "pdf" {
        let mut jpeg_buf = Vec::new();
        let is_gray = matches!(cfg.mode, ScanMode::Gray | ScanMode::Lineart);
        let mut enc = JpegEncoder::new_with_quality(&mut jpeg_buf, cfg.jpeg_quality);
        enc.encode_image(img)
            .map_err(|e| format!("JPEG encode for PDF failed: {e}"))?;
        let pdf = wrap_jpeg_as_pdf(&jpeg_buf, img.width(), img.height(), cfg.dpi, is_gray);
        let mut f = File::create(path).map_err(|e| format!("Cannot create {}: {e}", cfg.output))?;
        f.write_all(&pdf)
            .map_err(|e| format!("Failed writing PDF {}: {e}", cfg.output))?;
        return Ok(());
    }

    if ext == "jpg" || ext == "jpeg" {
        let mut f = File::create(path).map_err(|e| format!("Cannot create {}: {e}", cfg.output))?;
        let mut enc = JpegEncoder::new_with_quality(&mut f, cfg.jpeg_quality);
        enc.encode_image(img)
            .map_err(|e| format!("Failed writing JPEG {}: {e}", cfg.output))?;
        return Ok(());
    }

    img.save(path)
        .map_err(|e| format!("Failed saving {}: {e}", cfg.output))
}

fn run() -> Result<(), String> {
    let Some(cfg) = parse_args()? else {
        return Ok(());
    };
    let mut scanner = AjaxScanner::open()?;
    let img = scanner.scan_flatbed(&cfg)?;
    save_output(&img, &cfg)?;
    writeln!(
        io::stdout(),
        "Saved {} ({}x{}, {}, {} dpi)",
        cfg.output,
        img.width(),
        img.height(),
        cfg.mode.as_str(),
        cfg.dpi
    )
    .ok();
    Ok(())
}

fn main() {
    if let Err(err) = run() {
        eprintln!("ERROR: al1035-scan: {err}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ajax_command_layout() {
        let pkt = build_ajax_cmd(OP_SEND_SCAN_WINDOW, 0, 64, 0x1234_5678);
        assert_eq!(&pkt[0..8], b"#AJAX123");
        assert_eq!(u64::from_le_bytes(pkt[8..16].try_into().unwrap()), 64);
        assert_eq!(u32::from_le_bytes(pkt[16..20].try_into().unwrap()), 0x1234_5678);
        assert_eq!(u16::from_le_bytes(pkt[20..22].try_into().unwrap()), 0x0024);
        assert_eq!(u16::from_le_bytes(pkt[22..24].try_into().unwrap()), 0);
    }

    #[test]
    fn scan_window_layout() {
        let win = build_scan_window(300, 2480, 3508, 5);
        assert_eq!(u16::from_le_bytes(win[0..2].try_into().unwrap()), 300);
        assert_eq!(u16::from_le_bytes(win[2..4].try_into().unwrap()), 300);
        assert_eq!(u32::from_le_bytes(win[12..16].try_into().unwrap()), 2480);
        assert_eq!(u32::from_le_bytes(win[16..20].try_into().unwrap()), 3508);
        assert_eq!(u16::from_le_bytes(win[24..26].try_into().unwrap()), 0);
        assert_eq!(u16::from_le_bytes(win[26..28].try_into().unwrap()), 5);
    }

    #[test]
    fn gamma_table_bounds() {
        let tbl = build_gamma_table(2.2);
        assert_eq!(u16::from_le_bytes(tbl[0..2].try_into().unwrap()), 0);
        assert_eq!(u16::from_le_bytes(tbl[510..512].try_into().unwrap()), 255);
        for i in 0..256 {
            let v = u16::from_le_bytes(tbl[i * 2..i * 2 + 2].try_into().unwrap());
            assert!(v <= 255);
        }
    }

    #[test]
    fn pdf_wrapper_structure() {
        let pdf = wrap_jpeg_as_pdf(&[0xFF, 0xD8, 0xFF, 0xD9], 2480, 3508, 300, false);
        let text = String::from_utf8_lossy(&pdf);
        assert!(text.starts_with("%PDF-1.4"));
        assert!(text.contains("/DeviceRGB"));
        assert!(text.contains("/Width 2480 /Height 3508"));
        assert!(text.ends_with("%%EOF\n"));
    }
}
