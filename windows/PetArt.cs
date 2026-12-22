// SPDX-License-Identifier: MIT
// The same embedded 3 x 2 transparent atlas is used for the desktop and chat.
// The first five cells are the characters. The last is Weite asleep.
using System;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.Drawing.Imaging;
using System.Drawing.Text;

namespace OpenCoT {
    internal sealed class PetArt {
        internal const int Width = 190, Height = 224;
        internal static readonly string[] Ids = { "weite", "modou", "xiaohe", "huazhi", "mengdie" };
        internal static readonly string[] Names = { "维特", "墨豆", "小禾", "花知", "梦蝶" };
        static readonly int[] Accent = { 0x17ac9b, 0xffad52, 0x81be50, 0xf75d7e, 0x8860d7 };
        static readonly int[] Center = { 252, 238, 222, 242, 224, 211 };
        static Color C(int rgb) { return Color.FromArgb(unchecked((int)0xff000000)|rgb); }
        static Color A(int a,int rgb) { return Color.FromArgb(a,C(rgb)); }
        internal static int Index(string id) { return Math.Max(0, Array.IndexOf(Ids, id)); }

        static Bitmap LoadAtlas() {
            using(var stream=typeof(PetArt).Assembly.GetManifestResourceStream("OpenCoT.Ants.png"))
            using(var image=new Bitmap(stream)) {
                if(image.Width!=1536 || image.Height!=1024)throw new InvalidOperationException("桌宠图集尺寸错误。");
                return image.Clone(new Rectangle(0,0,image.Width,image.Height),PixelFormat.Format32bppPArgb);
            }
        }
        static readonly Bitmap Atlas=LoadAtlas();
        static void DrawAnt(Graphics g,int cell,RectangleF destination,bool portrait) {
            int side=portrait?326:504;
            float x=512*(cell%3)+Center[cell]-side/2f;
            if(!portrait)x=512*(cell%3)+4;
            float y=512*(cell/3)+(portrait?0:3);
            g.InterpolationMode=InterpolationMode.HighQualityBicubic;
            g.PixelOffsetMode=PixelOffsetMode.HighQuality;
            g.DrawImage(Atlas,destination,new RectangleF(x,y,side,side),GraphicsUnit.Pixel);
        }
        static void Spark(Graphics g,float x,float y,float size) {
            var snap=g.Save();
            g.TranslateTransform(x,y);
            g.ScaleTransform(size,size);
            using(var path=new GraphicsPath()) {
                path.AddBezier(0,-1,.12f,-.24f,.2f,-.16f,.85f,0);
                path.AddBezier(.85f,0,.2f,.16f,.12f,.24f,0,1);
                path.AddBezier(0,1,-.12f,.24f,-.2f,.16f,-.85f,0);
                path.AddBezier(-.85f,0,-.2f,-.16f,-.12f,-.24f,0,-1);
                using(var b=new SolidBrush(C(0xffc254)))g.FillPath(b,path);
                using(var p=new Pen(Color.White,.1f))g.DrawPath(p,path);
            }
            g.Restore(snap);
        }
        static void Caption(Graphics g,RectangleF rect,string text,Color dot,float size) {
            using(var path=new GraphicsPath()){
                float d=rect.Height;
                path.AddArc(rect.X,rect.Y,d,d,90,180);path.AddArc(rect.Right-d,rect.Y,d,d,270,180);path.CloseFigure();
                using(var b=new SolidBrush(A(235,0x172c37)))g.FillPath(b,path);
                using(var p=new Pen(A(145,0xffffff),1))g.DrawPath(p,path);
            }
            if(dot.A!=0) {
                using(var b=new SolidBrush(dot))g.FillEllipse(b,rect.X+10,rect.Y+rect.Height/2-3,6,6);
                rect.X+=12;rect.Width-=12;
            }
            rect.X+=6;rect.Width-=12;
            using(var font=new Font("Microsoft YaHei UI",size,FontStyle.Bold,GraphicsUnit.Pixel))
            using(var sf=new StringFormat{Alignment=StringAlignment.Center,LineAlignment=StringAlignment.Center,Trimming=StringTrimming.EllipsisCharacter,FormatFlags=StringFormatFlags.NoWrap}){
                g.DrawString(text,font,Brushes.White,rect,sf);
            }
        }
        internal static Bitmap Frame(float scale,string id,string label,string state,double time,bool held,bool hover,string bubble) {
            int w=(int)Math.Ceiling(scale*Width), h=(int)Math.Ceiling(scale*Height);
            var frame=new Bitmap(w,h,PixelFormat.Format32bppPArgb);
            using(var g=Graphics.FromImage(frame)) {
                g.SmoothingMode=SmoothingMode.AntiAlias;
                g.TextRenderingHint=TextRenderingHint.AntiAliasGridFit;
                g.ScaleTransform(scale,scale);
                int kind=Index(id);
                int cell=kind==0&&state=="offline"?5:kind;
                float motion=(float)Math.Sin(time*3.2);
                float lift=held?8:state=="done"?Math.Abs(motion)*7:hover?4:1+motion;
                using(var b=new SolidBrush(A(12,0x222139))) {
                    for(int i=0;i<7;i++)g.FillEllipse(b,38+i*5,179+i,114-i*10,17-i*2);
                }
                float offset=(256-Center[cell])*160f/504;
                DrawAnt(g,cell,new RectangleF(15+offset,30-lift,160,160),false);
                if(state=="thinking"){
                    using(var brush=new SolidBrush(C(Accent[kind])))
                    for(int i=0;i<3;i++) {
                        float y=68+(float)Math.Sin(6*time-i)*3;
                        g.FillEllipse(Brushes.White,147+i*11,y,9,9);
                        g.FillEllipse(brush,148+i*11,y+1,7,7);
                    }
                }
                if(state=="approval"||state=="done"||hover){
                    Spark(g,27,94,8+motion*2);
                    Spark(g,157,64,10-motion*2);
                    Spark(g,167,78,5+motion);
                }
                Color dot=C(state=="approval"?0xffc254:state=="offline"?0xc6c6cc:state=="thinking"?0x9dbaff:0x48e8bf);
                int width=Math.Min(174,Math.Max(74,36+label.Length*13));
                Caption(g,new RectangleF((Width-width)/2,196,width,24),label,dot,12);
                if(!String.IsNullOrEmpty(bubble))Caption(g,new RectangleF(3,2,184,29),bubble,Color.Empty,12);
            }
            return frame;
        }
        internal static Bitmap Portrait(string id,int size) {
            var frame=new Bitmap(size,size,PixelFormat.Format32bppPArgb);
            using(var g=Graphics.FromImage(frame)){
                DrawAnt(g,Index(id),new RectangleF(0,0,size,size),true);
            }
            return frame;
        }
    }
}
