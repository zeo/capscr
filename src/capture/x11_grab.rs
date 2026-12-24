// persistent X11 region grabber for the recording loop. the generic per-frame
// path (xcap capture of a whole monitor, then crop) costs seconds per frame on
// some servers; one long-lived connection issuing GetImage for just the
// recorded rectangle keeps a 10-60fps cadence honest.

use std::fs::File;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

use anyhow::{anyhow, Result};
use image::RgbaImage;
use x11rb::connection::Connection;
use x11rb::protocol::shm::{ConnectionExt as _, Seg};
use x11rb::protocol::xproto::{ConnectionExt, ImageFormat, Window};
use x11rb::rust_connection::RustConnection;

// pixels the server writes and this process only reads
struct SharedPixels {
    seg: Seg,
    map: *mut libc::c_void,
    len: usize,
}

impl SharedPixels {
    // the descriptor travels over the socket, so a server on another machine
    // refuses it instead of attaching some unrelated segment of its own
    fn attach(conn: &RustConnection, len: usize) -> Result<Self> {
        let seg = conn.generate_id()?;
        let fd = unsafe { libc::memfd_create(c"capscr-x11-grab".as_ptr(), libc::MFD_CLOEXEC) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let file = unsafe { File::from_raw_fd(fd) };
        file.set_len(len as u64)?;
        let map = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                0,
            )
        };
        if map == libc::MAP_FAILED {
            return Err(std::io::Error::last_os_error().into());
        }
        let shared = Self { seg, map, len };
        conn.shm_attach_fd(seg, OwnedFd::from(file), false)?.check()?;
        Ok(shared)
    }

    fn pixels(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.map.cast(), self.len) }
    }
}

impl Drop for SharedPixels {
    fn drop(&mut self) {
        unsafe {
            libc::munmap(self.map, self.len);
        }
    }
}

pub struct X11RegionGrabber {
    conn: RustConnection,
    root: Window,
    shared: Option<SharedPixels>,
    try_shared: bool,
}

impl X11RegionGrabber {
    pub fn new() -> Result<Self> {
        let (conn, screen_num) = x11rb::connect(None)?;
        let screen = conn
            .setup()
            .roots
            .get(screen_num)
            .ok_or_else(|| anyhow!("X11 screen {screen_num} missing"))?;
        Ok(Self {
            root: screen.root,
            conn,
            shared: None,
            try_shared: true,
        })
    }

    // grab a root-relative rectangle as opaque RGBA. the rect is clamped to
    // the root's CURRENT bounds (queried per grab — servers like WSLg resize
    // the root dynamically, so the connection-setup dimensions go stale)
    // because GetImage errors on any out-of-bounds pixel
    pub fn grab(&mut self, x: i32, y: i32, width: u32, height: u32) -> Result<RgbaImage> {
        let geom = self.conn.get_geometry(self.root)?.reply()?;
        let (root_w, root_h) = (geom.width as i32, geom.height as i32);
        let x0 = x.clamp(0, root_w - 1);
        let y0 = y.clamp(0, root_h - 1);
        let w = width.min((root_w - x0) as u32).max(1) as u16;
        let h = height.min((root_h - y0) as u32).max(1) as u16;

        if self.try_shared {
            match self.grab_shared(x0 as i16, y0 as i16, w, h) {
                Ok(image) => return Ok(image),
                Err(e) => {
                    tracing::info!("x11 shared memory unavailable ({e:#}); using the socket");
                    self.shared = None;
                    self.try_shared = false;
                }
            }
        }

        let reply = self
            .conn
            .get_image(
                ImageFormat::Z_PIXMAP,
                self.root,
                x0 as i16,
                y0 as i16,
                w,
                h,
                !0,
            )?
            .reply()?;
        bgrx_to_rgba(reply.depth, &reply.data, w, h)
    }

    fn grab_shared(&mut self, x: i16, y: i16, w: u16, h: u16) -> Result<RgbaImage> {
        let len = w as usize * h as usize * 4;
        let shared = match self.shared.take() {
            Some(shared) if shared.len >= len => shared,
            outgrown => {
                if let Some(old) = outgrown {
                    self.conn.shm_detach(old.seg)?;
                }
                SharedPixels::attach(&self.conn, len)?
            }
        };
        let reply = self
            .conn
            .shm_get_image(
                self.root,
                x,
                y,
                w,
                h,
                !0,
                ImageFormat::Z_PIXMAP.into(),
                shared.seg,
                0,
            )?
            .reply()?;
        let image = bgrx_to_rgba(reply.depth, shared.pixels(), w, h);
        self.shared = Some(shared);
        image
    }
}

// ZPixmap at depth 24/32 on little-endian servers is BGRX
fn bgrx_to_rgba(depth: u8, bgrx: &[u8], w: u16, h: u16) -> Result<RgbaImage> {
    if depth != 24 && depth != 32 {
        return Err(anyhow!("unsupported root depth {depth}"));
    }
    let expected = (w as usize) * (h as usize) * 4;
    if bgrx.len() < expected {
        return Err(anyhow!("short GetImage reply: {} < {expected}", bgrx.len()));
    }
    let rgba: Vec<[u8; 4]> = bgrx[..expected]
        .as_chunks::<4>()
        .0
        .iter()
        .map(|&[b, g, r, _]| [r, g, b, 255])
        .collect();
    RgbaImage::from_raw(w as u32, h as u32, rgba.into_flattened())
        .ok_or_else(|| anyhow!("frame buffer size mismatch"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use x11rb::protocol::xproto::{ChangeGCAux, CreateGCAux, Rectangle};

    #[test]
    fn shared_and_socket_grabs_return_the_same_pixels() {
        let Ok(mut grabber) = X11RegionGrabber::new() else {
            eprintln!("skipped: no X11 display");
            return;
        };
        let (conn, root) = (&grabber.conn, grabber.root);
        // nothing else may draw between the two grabs of a pair
        conn.grab_server().unwrap();
        let gc = conn.generate_id().unwrap();
        conn.create_gc(gc, root, &CreateGCAux::new()).unwrap();
        for i in 0..40i16 {
            let color = (i as u32 + 1).wrapping_mul(0x9e3779b1) & 0xffffff;
            conn.change_gc(gc, &ChangeGCAux::new().foreground(color))
                .unwrap();
            let bar = Rectangle {
                x: i * 7,
                y: i * 5,
                width: 60,
                height: 40,
            };
            conn.poly_fill_rectangle(root, gc, &[bar]).unwrap();
        }

        // grows, shrinks, then runs past the edge of the screen
        for (x, y, w, h) in [
            (3, 5, 40, 30),
            (0, 0, 301, 203),
            (17, 9, 64, 48),
            (100, 50, 40000, 40000),
        ] {
            let shared = grabber.grab(x, y, w, h).unwrap();
            if !grabber.try_shared {
                eprintln!("skipped: the display has no shared memory");
                return;
            }
            grabber.try_shared = false;
            assert!(grabber.grab(x, y, w, h).unwrap() == shared);
            grabber.try_shared = true;
        }
    }
}
