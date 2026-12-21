// SPDX-License-Identifier: MIT
// Render the console's OpenCoT mark at native Windows icon sizes.
using System;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Drawing.Imaging;
using System.IO;

static class Artwork {
    static void Logo(Graphics g, float x, float y, float size) {
        var state = g.Save();
        g.TranslateTransform(x, y);
        g.ScaleTransform(size/40, size/40);
        using (var path = new GraphicsPath()) {
            path.AddArc(0,0,20,20,180,90); path.AddArc(20,0,20,20,270,90);
            path.AddArc(20,20,20,20,0,90); path.AddArc(0,20,20,20,90,90);
            path.CloseFigure();
            using (var fill = new LinearGradientBrush(new Point(0,0),new Point(32,40),
                    Color.FromArgb(5,138,123),Color.FromArgb(11,58,74))) g.FillPath(fill,path);
        }
        using (var pen = new Pen(Color.FromArgb(103,244,211),4)) {
            pen.StartCap = pen.EndCap = LineCap.Round;
            g.DrawArc(pen,6,6,28,28,49,262);
            g.DrawLine(pen,25,20,34,20);
            pen.Color = Color.White;
            pen.Width = 3.4f;
            g.DrawArc(pen,13,13,14,14,47,266);
        }
        g.Restore(state);
    }
    static void Main() {
        var sizes = new [] {16,20,24,32,40,48,64,128,256};
        using (var file = new BinaryWriter(File.Create("agent.ico")))
        using (var data = new MemoryStream()) {
            file.Write((short)0); file.Write((short)1); file.Write((short)sizes.Length);
            foreach (int s in sizes) using (var bitmap = new Bitmap(s,s))
            using (var g = Graphics.FromImage(bitmap)) {
                g.SmoothingMode = SmoothingMode.AntiAlias;
                g.PixelOffsetMode = PixelOffsetMode.Half;
                Logo(g,0,0,s);
                int position = (int)data.Position;
                bitmap.Save(data,ImageFormat.Png);
                file.Write((byte)s); file.Write((byte)s); file.Write((short)0);
                file.Write((short)1); file.Write((short)32);
                file.Write((int)data.Position-position); file.Write(6+sizes.Length*16+position);
            }
            file.Write(data.ToArray());
        }
        using (var image = new Bitmap(164,314,PixelFormat.Format24bppRgb))
        using (var g = Graphics.FromImage(image)) {
            g.SmoothingMode = SmoothingMode.AntiAlias;
            g.Clear(Color.FromArgb(16,34,54));
            for (int r=48; r<300; r+=13)
                using (var p = new Pen(Color.FromArgb(66-r/5,91,235,211),1))
                    g.DrawEllipse(p,82-r,118-r,2*r,2*r);
            Logo(g,49,85,66);
            using (var font = new Font("Segoe UI",14,FontStyle.Bold))
            using (var label = new Font("Segoe UI",10))
            using (var mint = new SolidBrush(Color.FromArgb(103,244,211))) {
                g.DrawString("OpenCoT",font,Brushes.White,18,245);
                g.DrawString("AGENT   /   WIN64",label,mint,19,273);
            }
            image.Save("panel.bmp",ImageFormat.Bmp);
        }
        using (var image = new Bitmap(150,57,PixelFormat.Format24bppRgb))
        using (var g = Graphics.FromImage(image)) {
            g.SmoothingMode = SmoothingMode.AntiAlias;
            g.Clear(Color.White);
            Logo(g,95,8,40);
            image.Save("header.bmp",ImageFormat.Bmp);
        }
    }
}
