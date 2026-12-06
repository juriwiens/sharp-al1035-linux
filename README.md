# sharp-al1035-linux

Native Linux **CUPS raster filter (`rastertoal1035`)**, PPD, and **flatbed scanner CLI (`al1035-scan`)** for the **Sharp AL-1035 / AL-1035WH** monochrome laser multifunction printer & color scanner (USB `04dd:9390`).

## Background

The Sharp AL-1035 is a legacy GDI ("Winprinter") MFP with no official Linux or macOS drivers (IEEE-1284 `CMD:MFPXDMA`).

### Printing (`AVGDI`, USB Interface 1)

1. Standard **PJL** job header ending with `@PJL ENTER LANGUAGE=AVGDI\r\n`
2. Per page: `\x1bE` + a **32-byte little-endian `GDI\0` header** (`width`, `height`, `uncompressed_bytes`, `compressed_bytes`, black-pixel `popcount`, firmware `PaperSize` code `39` / `0x27`, `media_type`, flags `[1, 0, 1, 1, 0, 1]`)
3. **JBIG1** compressed 1-bit monochrome bitmap (`1 = black, 0 = white`, width padded to 32 pixels, single stripe `L0 = height`, `MX = 0`, `ORDER = 3`, `OPTIONS = 0x40` / `LRLTWO`, 20-byte BIH stripped, zero-padded to 4-byte multiple)
4. PJL trailer: `\x1bE\x1b%-12345X@PJL\r\n@PJL               EOJ\r\n\x1b%-12345X`

### Flatbed Scanning (`AJAX`, USB Interface 0)

- Bulk endpoints `0x02` (OUT) and `0x82` (IN), 64-byte `#AJAX123` commands and 32-byte `AJAX` status responses
- Supports **300 dpi** and **600 dpi** optical resolution, **24-bit color** (`mode=5`), **8-bit grayscale** (`mode=4`), and software **lineart**, with 16-pixel width alignment and 256× `u16` (`0..255`) gamma tables

## Requirements

- Rust toolchain (`cargo` / `rustc`)
- Printing: `cups`, `cups-filters`, `jbigkit-bin` (`pbmtojbg`), and optionally `avahi-daemon` for AirPrint / Bonjour sharing
- Scanning: `libusb-1.0-0-dev` and `pkg-config` (build time), `libusb-1.0-0` (runtime)

## Build & Install (Debian / Ubuntu)

```bash
# Build both printer filter and flatbed scanner CLI
cargo build --release

# Install printer filter + PPD
sudo install -m 0755 target/release/rastertoal1035 /usr/lib/cups/filter/rastertoal1035
sudo install -m 0644 ppd/sharp-al1035.ppd /usr/share/cups/model/sharp-al1035.ppd

# Install flatbed scanner CLI + udev rule (allows non-root scanning via 'scanner' group)
sudo install -m 0755 target/release/al1035-scan /usr/local/bin/al1035-scan
sudo install -m 0644 udev/60-sharp-al1035-scanner.rules /etc/udev/rules.d/60-sharp-al1035-scanner.rules
sudo usermod -aG scanner "$USER"
sudo udevadm control --reload-rules && sudo udevadm trigger
```

> To build only the zero-dependency CUPS filter without `libusb`:
> `cargo build --release --no-default-features --bin rastertoal1035`

### Flatbed Scanner Usage

```bash
al1035-scan scan.pdf --dpi 300 --mode color
al1035-scan scan.png --dpi 600 --mode gray
al1035-scan scan.jpg --dpi 300 --mode color --rotate 180
al1035-scan --help
```

Then add the USB printer in CUPS:

```bash
URI=$(sudo lpinfo -v | awk '/04dd|AL-1035|SHARP/ {print $2; exit}')
sudo lpadmin -p Sharp-AL-1035 -E -v "$URI" -P /usr/share/cups/model/sharp-al1035.ppd -o printer-is-shared=true
```

### AirPrint / macOS & iOS Sharing

Enable LAN sharing and set `DefaultPaperSize A4` (otherwise CUPS may advertise US Letter/Legal as `media-ready` to iOS AirPrint):

```bash
sudo cupsctl --share-printers --remote-any
echo "DefaultPaperSize A4" | sudo tee -a /etc/cups/cupsd.conf
sudo systemctl enable --now avahi-daemon
sudo systemctl restart cups avahi-daemon
```

## License

MIT License — see [LICENSE](LICENSE).

## Disclaimer

This is an unofficial, independent open-source project created solely for interoperability with owned hardware. It is not affiliated with, endorsed by, or supported by Sharp Corporation or Avision Inc. Sharp and AL-1035 are trademarks of their respective owners.
