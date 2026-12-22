// SPDX-License-Identifier: MIT
// Original vector characters. Everything, including the shadow, is drawn on a
// premultiplied alpha surface so empty pixels pass through to the desktop.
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
        static readonly int[] Light = { 0xfffdf6, 0x54526a, 0xfffdf4, 0xffc57b, 0xeee2ff };
        static readonly int[] Dark = { 0xf1dac6, 0x292638, 0xe8ead4, 0xf17c45, 0xb49bee };
        static readonly int[] Accent = { 0x17ac9b, 0xffad52, 0x81be50, 0xf75d7e, 0x8860d7 };
        static readonly int[] Ink = { 0x503d42, 0x28213b, 0x374b3a, 0x673632, 0x493367 };
        static Color C(int argb) { return Color.FromArgb(unchecked((int)0xff000000)|argb); }
        static Color A(int alpha,int rgb) { return Color.FromArgb(alpha,C(rgb)); }
        static readonly Color white = C(0xffffff), pink = C(0xffabaa), gold = C(0xffcf57);
        readonly Color light, dark, accent, ink;
        readonly Graphics g;
        readonly int kind;
        readonly double time;
        readonly string state;
        readonly bool held, hover;
        internal static int Index(string id) { return Math.Max(0, Array.IndexOf(Ids, id)); }

        PetArt(Graphics draw, string role, string status, double seconds, bool drag, bool focus) {
            g = draw;
            g.SmoothingMode = SmoothingMode.AntiAlias;
            g.TextRenderingHint = TextRenderingHint.AntiAliasGridFit;
            g.PixelOffsetMode = PixelOffsetMode.HighQuality;
            kind = Index(role);
            light = C(Light[kind]); dark = C(Dark[kind]); ink = C(Ink[kind]); accent = C(Accent[kind]);
            time = seconds; state = status; held = drag; hover = focus;
        }
        static Pen Stroke(Color color,float width) {
            return new Pen(color,width) { StartCap=LineCap.Round,EndCap=LineCap.Round,LineJoin=LineJoin.Round };
        }
        void Oval(Color color,float x,float y,float w,float h,float line=0) {
            using(var b = new SolidBrush(color)) g.FillEllipse(b,x-w/2,y-h/2,w,h);
            if(line>0) using(var p=Stroke(ink,line)) g.DrawEllipse(p,x-w/2,y-h/2,w,h);
        }
        void Paint(GraphicsPath path,Color a,Color b,float stroke=2.5f) {
            var r=path.GetBounds();
            r.Inflate(1,1);
            using(var brush = new LinearGradientBrush(r,a,b,78f)) g.FillPath(brush,path);
            if(stroke>0) using(var p=Stroke(ink,stroke)) g.DrawPath(p,path);
        }
        void Shape(Color a,Color b,float stroke,params float[] xy) {
            var pts=new PointF[xy.Length/2];
            for(int i=0;i<pts.Length;i++) pts[i]=new PointF(xy[2*i],xy[2*i+1]);
            using(var path=new GraphicsPath()) {
                path.AddBeziers(pts); path.CloseFigure(); Paint(path,a,b,stroke);
            }
        }
        void Arc(Color color,float width,float x,float y,float w,float h,float from,float sweep) {
            using(var p=Stroke(color,width)) g.DrawArc(p,x,y,w,h,from,sweep);
        }
        void Flower(float x,float y,float size) {
            var snap=g.Save();
            g.TranslateTransform(x,y); g.ScaleTransform(size,size);
            for(int i=0;i<5;i++) {
                Oval(C(0xff7793),0,-7,9.5f,12,1.1f); g.RotateTransform(72);
            }
            Oval(gold,0,0,11,11,1.4f); Oval(white,-2,-2,3,3);
            g.Restore(snap);
        }
        void Star(float x,float y,float size,float angle,Color color) {
            var snap=g.Save(); g.TranslateTransform(x,y); g.RotateTransform(angle);
            var points=new PointF[10];
            for(int i=0;i<10;i++){
                double a=i*Math.PI/5-Math.PI/2;
                float r=(i%2==0?1f:.54f)*size;
                points[i]=new PointF((float)Math.Cos(a)*r,(float)Math.Sin(a)*r);
            }
            using(var b=new SolidBrush(color))g.FillPolygon(b,points);
            using(var p=Stroke(ink,size*.12f))g.DrawPolygon(p,points);
            g.Restore(snap);
        }
        void Side(bool left,bool back) {
            float pulse=(float)Math.Sin(time*3);
            var snap=g.Save();
            if(left)g.ScaleTransform(-1,1);
            if(back) {
                if(kind==4) {
                    g.RotateTransform(pulse*5);
                    Shape(C(0xf6a5f2),C(0x7565e4),2, 23,32, 72,-31,102,-5,62,36, 88,55,60,83,23,51);
                    Oval(C(0xffefbc),64,17,12,15); Oval(C(0xcbb8ff),58,48,11,10);
                } else if(!left&&(kind==0||kind==3)) {
                    var tail=g.Save(); g.TranslateTransform(23,55);g.RotateTransform(6*pulse);
                    if(kind==0){
                        Arc(ink,19,-3,-47,48,58,321,132);
                        Arc(dark,14,-3,-47,48,58,321,132);
                        Arc(accent,3,-3,-47,48,58,328,11);
                    } else {
                        Shape(light,dark,2.5f, 0,0, 9,-22,39,-14,46,-55, 78,-5,54,28,0,12);
                        Shape(white,C(0xffedd3),0, 31,-27,39,-34,46,-44,46,-51, 51,-44,56,-33,56,-26, 48,-25,48,-19,46,-17, 43,-26,37,-22,31,-27);
                    }
                    g.Restore(tail);
                }
                Oval(dark,19,66+(held&&left?5:0),26,16,2.5f);
            } else {
                var hand=g.Save();
                g.TranslateTransform(32,49);
                g.RotateTransform((left&&(hover||state=="done")?-22+24*pulse:32));
                Oval(light,0,0,16,24,2.3f);
                g.Restore(hand);
            }
            g.Restore(snap);
        }
        void Ear(bool left) {
            var snap=g.Save();
            if(left)g.ScaleTransform(-1,1);
            if(kind==0||kind==3) {
                Shape(light,dark,2.7f, 10,-29, 41,-62,51,-59,48,-9, 45,2,27,-18,10,-29);
                Shape(pink,C(0xff7f82),0, 23,-27, 42,-44,42,-43,42,-14, 30,-15,28,-26,23,-27);
            } else if(kind==1) {
                Oval(dark,35,-28,30,29,2.6f);Oval(C(0x9e8085),35,-28,15,14);
            } else if(kind==2) {
                g.TranslateTransform(26,-22);g.RotateTransform((float)(left?-9:16)+3*(float)Math.Cos(time*3));
                Shape(light,dark,2.5f,-10,1,-28,-48,9,-65,10,-6,10,8,-6,9,-10,1);
                Oval(pink,-3,-21,9,30);
            } else {
                using(var p=Stroke(ink,2.8f))g.DrawBezier(p,6,-21,3,-38,21,-59,31,-47);
                Star(32,-46,7,15,gold);
            }
            g.Restore(snap);
        }
        void Eye(bool left) {
            var snap=g.Save();
            g.TranslateTransform(left?-21:21,4);
            Color pupil=kind==1?C(0xffedcd):ink;
            if(state=="done"||hover&&!held&&left&&time%3<.5)Arc(pupil,3.6f,-6,-3,12,11,190,160);
            else if(time%4.2<.13)Arc(pupil,3,-5,-4,10,8,35,110);
            else {
                Oval(pupil,0,0,10.6f,14);
                Oval(kind==1?dark:white,-1.4f,-3,3.6f,4);
                Oval(kind==1?C(0xdf8f36):C(0xa3766d),1.7f,3.3f,3,2.6f);
            }
            g.Restore(snap);
        }
        void Body() {
            Side(true,true);Side(false,true);
            Shape(light,dark,2.6f, -34,54,-34,2,34,2,34,54,34,78,-34,78,-34,54);
            Oval(kind==1?C(0x615a74):C(0xffffed),0,53,38,25);
            Shape(accent,C(0x135d64),2.2f,-35,26,-24,14,21,14,36,26,40,51,-40,51,-35,26);
            if(kind==0)Star(0,43,10,6,gold);
            if(kind==1) {
                using(var p=Stroke(gold,3)){
                    g.DrawLine(p,-2,40,-2,51);g.DrawLine(p,-2,40,7,37);
                }
                Oval(gold,-6,51,10,7);
            }
            if(kind==2)Oval(gold,0,43,13,13,1.8f);
            if(kind==3)Flower(0,43,.7f);
            if(kind==4)Star(0,42,9,12,C(0xffefa5));
            Side(true,false);Side(false,false);
        }
        void Head() {
            Ear(true); Ear(false);
            Shape(light,dark,2.9f, -52,6,-52,-16,-39,-35,0,-35, 39,-35,52,-16,52,6, 52,48,-52,48,-52,6);
            if(kind==3){
                Shape(white,C(0xffeacf),0,-49,7,-35,-8,-14,-1,0,12,14,-1,35,-8,49,7,49,45,-49,45,-49,7);
            }
            if(kind==0){
                for(int i=-1;i<=1;i++)Oval(C(0xf3d7ba),i*9,-27,5,i==0?13:8);
                Star(-36,-24,11,-12,gold);
            }
            if(kind==1) {
                Arc(ink,7,-51,-41,102,88,176,187);
                Arc(accent,3,-51,-41,102,88,202,136);
                for(int i=-1;i<=1;i+=2){
                    Oval(accent,i*52,5,17,33,2.6f);
                    Oval(C(0xffdf90),i*54,3,5,18);
                }
            }
            if(kind==2){
                Shape(C(0xbde368),accent,2,0,-32,-18,-31,-21,-42,-22,-49,-8,-50,-2,-42,0,-32);
                Shape(C(0xe1f282),accent,2,0,-32,0,-49,8,-54,23,-55,22,-39,14,-32,0,-32);
            }
            if(kind==3)Flower(35,-22,1.15f);
            if(kind==4){
                Arc(C(0x9570d1),3,-25,-41,45,25,20,132);
                Star(-32,-22,9,11,C(0xffdf6b));
            }
            Oval(A(145,0xff908b),-33,14,14,8);Oval(A(145,0xff908b),33,14,14,8);
            Eye(true);Eye(false);
            Color face=kind==1?white:ink;
            Oval(face,0,7,5.7f,4);
            if(held)Oval(face,0,15,5,6);
            else {
                Arc(face,2,-8,7,8,8,0,148);
                Arc(face,2,0,7,8,8,32,148);
            }
        }
        static void Caption(Graphics g,RectangleF rect,string text,Color dot,float size) {
            using(var path=new GraphicsPath()){
                float d=rect.Height;
                path.AddArc(rect.X,rect.Y,d,d,90,180);path.AddArc(rect.Right-d,rect.Y,d,d,270,180);path.CloseFigure();
                using(var b=new SolidBrush(A(235,0x172c37)))g.FillPath(b,path);
                using(var p=Stroke(A(145,0xffffff),1))g.DrawPath(p,path);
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
                var art=new PetArt(g,id,state,time,held,hover);
                g.ScaleTransform(scale,scale);
                double motion=Math.Sin(time*3.2);
                for(int i=0;i<4;i++)art.Oval(A(17+i*3,0x0d162a),95,187,112-i*10,13-i*2);
                var body=g.Save();
                float y=111+(float)(state=="done"?-Math.Abs(motion*10):held?-8:motion*2);
                g.TranslateTransform(95,y);
                if(held)g.RotateTransform(-6);
                art.Body();
                g.TranslateTransform(0,(float)motion);
                g.RotateTransform((float)(hover&&!held?-6:motion*1.6));
                art.Head();
                g.Restore(body);
                if(state=="thinking")for(int i=0;i<3;i++)art.Oval(art.accent,153+i*11,75+(float)Math.Sin(6*time-i)*3,7,7,1.3f);
                if(state=="approval"||state=="done"||hover){
                    art.Star(24,92,7+(float)motion*2,17,gold);
                    art.Star(162,67,9-(float)motion*2,7,gold);
                }
                Color dot=state=="approval"?gold:state=="offline"?C(0xc6c6cc):state=="thinking"?C(0x9dbaff):C(0x48e8bf);
                int width=Math.Min(174,Math.Max(74,36+label.Length*13));
                Caption(g,new RectangleF((Width-width)/2,196,width,24),label,dot,12);
                if(!String.IsNullOrEmpty(bubble))Caption(g,new RectangleF(3,2,184,29),bubble,Color.Empty,12);
            }
            return frame;
        }
        internal static Bitmap Portrait(string id,int size) {
            var frame=new Bitmap(size,size,PixelFormat.Format32bppPArgb);
            using(var g=Graphics.FromImage(frame)){
                var art=new PetArt(g,id,"ready",1,false,false);
                g.ScaleTransform(size/128f,size/128f);g.TranslateTransform(64,79);
                art.Head();
            }
            return frame;
        }
    }
}
