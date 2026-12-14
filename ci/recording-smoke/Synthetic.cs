using System;
using System.Drawing;
using System.Drawing.Imaging;
using System.Runtime.InteropServices;
using System.Threading;
using System.Windows.Forms;

// A local, borderless test card. Alternating intensities keep the GIF moving.
// Red before pause, blue only while paused, green on resume.
public static class Synthetic {
    [StructLayout(LayoutKind.Sequential)] struct PointXY { public int x, y; }
    [DllImport("user32.dll")] static extern IntPtr WindowFromPoint(PointXY pt);
    [DllImport("user32.dll")] static extern IntPtr SetThreadDpiAwarenessContext(IntPtr context);
    static volatile int stage = 1, painted;
    static IntPtr window;
    static readonly ManualResetEvent ready = new ManualResetEvent(false);

    public static void Start() {
        var thread = new Thread(() => {
            SetThreadDpiAwarenessContext(new IntPtr(-4));
            using (var form = new Form())
            using (var timer = new System.Windows.Forms.Timer()) {
                form.FormBorderStyle = FormBorderStyle.None;
                form.StartPosition = FormStartPosition.Manual;
                form.Bounds = new Rectangle(0,0,540,400);
                form.ShowInTaskbar = false;
                window = form.Handle;
                int value = 160;
                timer.Interval = 200;
                timer.Tick += (s,e) => {
                    int current = stage;
                    if (current == 0) { form.Close(); return; }
                    value = 400 - value;
                    form.BackColor = current == 1 ? Color.FromArgb(value,12,12) :
                        current == 2 ? Color.FromArgb(12,12,value) : Color.FromArgb(12,value,12);
                    form.Refresh();
                    painted = current;
                    ready.Set();
                };
                timer.Start();
                Application.Run(form);
            }
        });
        thread.IsBackground = true;
        thread.SetApartmentState(ApartmentState.STA);
        thread.Start();
        if (!ready.WaitOne(5000)) throw new Exception("Test window did not paint");
    }

    public static void CheckTarget() {
        IntPtr old = SetThreadDpiAwarenessContext(new IntPtr(-4));
        if (old == IntPtr.Zero) throw new Exception("No physical pixel context");
        try {
            foreach (int x in new int[]{80,260,439})
                foreach (int y in new int[]{80,200,319})
                    if (WindowFromPoint(new PointXY{x=x,y=y}) != window)
                        throw new Exception("Synthetic region obscured");
        } finally { SetThreadDpiAwarenessContext(old); }
    }

    public static void SetStage(int next) {
        stage = next;
        if (next != 0 && !SpinWait.SpinUntil(() => painted == next, 3000))
            throw new Exception("Fixture failed to change color");
    }

    public static void Decode(string path, long activeMs) {
        using (var gif = (Bitmap)Image.FromFile(path)) {
            if (gif.RawFormat.Guid != ImageFormat.Gif.Guid || gif.Width != 360 || gif.Height != 240)
                throw new Exception("Invalid GIF or dimensions");
            int frames = gif.GetFrameCount(FrameDimension.Time);
            byte[] delays = gif.GetPropertyItem(0x5100).Value;
            if (frames < 4 || delays.Length < frames*4) throw new Exception("Incomplete GIF timing");
            long ms = 0;
            int reds = 0, greens = 0, bad = 0;
            for (int i=0; i<frames; ++i) {
                gif.SelectActiveFrame(FrameDimension.Time, i);
                ms += 10L*BitConverter.ToUInt32(delays, 4*i);
                Color c = gif.GetPixel(180,120);
                if (c.R > 110 && c.G < 75 && c.B < 75 && greens == 0) reds++;
                else if (c.G > 110 && c.R < 75 && c.B < 75) greens++;
                else bad++;
            }
            Console.WriteLine("GIF 360x240 frames={0} durationMs={1} activeMs={2} red={3} green={4} unexpected={5}",
                frames, ms, activeMs, reds, greens, bad);
            if (reds < 2 || greens < 2 || bad != 0 || ms < 2000 || Math.Abs(ms-activeMs) > 900)
                throw new Exception("Missing fixture phase, leaked paused pixels or invalid duration");
        }
    }
}
