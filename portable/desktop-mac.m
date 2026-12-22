// SPDX-License-Identifier: MIT
// Process-local visual and accessibility controller. No prompts, global input tap or file capture.
#import <Cocoa/Cocoa.h>
#import <ApplicationServices/ApplicationServices.h>
#import <Carbon/Carbon.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>
#import <CommonCrypto/CommonDigest.h>
#import <sys/sysctl.h>
#import <unistd.h>

static NSString *digest(NSData *data) {
    unsigned char bytes[CC_SHA256_DIGEST_LENGTH];
    CC_SHA256(data.bytes,(CC_LONG)data.length,bytes);
    NSMutableString *out=[NSMutableString string];
    for (int i=0;i<CC_SHA256_DIGEST_LENGTH;i++) [out appendFormat:@"%02x",bytes[i]];
    return out;
}

static BOOL ready(void) {
    if (!geteuid() || !AXIsProcessTrusted() || !CGPreflightScreenCaptureAccess() || IsSecureEventInputEnabled()) return NO;
    NSDictionary *session=CFBridgingRelease(CGSessionCopyCurrentDictionary());
    return [session[(__bridge NSString *)kCGSessionOnConsoleKey] boolValue] &&
        [session[(__bridge NSString *)kCGSessionUserIDKey] unsignedIntValue]==getuid() &&
        ![session[@"CGSSessionScreenIsLocked"] boolValue];
}

static BOOL owner(pid_t pid) {
    struct kinfo_proc info={0};
    size_t length=sizeof(info);
    int mib[]={CTL_KERN,KERN_PROC,KERN_PROC_PID,pid};
    return pid>1 && sysctl(mib,4,&info,&length,NULL,0)==0 && length==sizeof(info)
        && info.kp_eproc.e_ucred.cr_uid==getuid() && info.kp_eproc.e_pcred.p_ruid==getuid();
}

static id attribute(AXUIElementRef element,CFStringRef key) {
    CFTypeRef value=NULL;
    if(!element||AXUIElementCopyAttributeValue(element,key,&value)!=kAXErrorSuccess)return nil;
    return CFBridgingRelease(value);
}

static BOOL focused(SCWindow *w,BOOL input) {
    AXUIElementRef system=AXUIElementCreateSystemWide();
    id app=attribute(system,kAXFocusedApplicationAttribute);
    CFRelease(system);
    pid_t pid=0;
    if(!app || AXUIElementGetPid((__bridge AXUIElementRef)app,&pid)!=kAXErrorSuccess ||
       pid!=w.owningApplication.processID) return NO;
    id window=attribute((__bridge AXUIElementRef)app,kAXFocusedWindowAttribute);
    if(!window)return NO;
    AXUIElementRef item=(__bridge AXUIElementRef)window;
    id pos=attribute(item,kAXPositionAttribute),size=attribute(item,kAXSizeAttribute);
    CGPoint p; CGSize s;
    if (!pos||!size||!AXValueGetValue((__bridge AXValueRef)pos,kAXValueCGPointType,&p)||
        !AXValueGetValue((__bridge AXValueRef)size,kAXValueCGSizeType,&s)||
        !CGRectEqualToRect(CGRectMake(p.x,p.y,s.width,s.height),w.frame))return NO;
    if(input){
        id target=attribute((__bridge AXUIElementRef)app,kAXFocusedUIElementAttribute);
        if(!target||[attribute((__bridge AXUIElementRef)target,kAXSubroleAttribute) isEqual:@"AXSecureTextField"])return NO;
    }
    // Bind the public AX coordinates to the actual frontmost window number.
    NSArray *stack=CFBridgingRelease(CGWindowListCopyWindowInfo(kCGWindowListOptionOnScreenOnly,kCGNullWindowID));
    for(NSDictionary *row in stack) {
        if([row[@"kCGWindowNumber"] unsignedIntValue]==w.windowID)
            return [row[@"kCGWindowOwnerPID"] intValue]==pid;
        CGRect rect;
        if(CGRectMakeWithDictionaryRepresentation((__bridge CFDictionaryRef)row[@"kCGWindowBounds"],&rect)&&
           CGRectIntersectsRect(rect,w.frame)&&[row[@"kCGWindowAlpha"] doubleValue]>0.01)return NO;
    }
    return NO;
}

static SCShareableContent *available(void) {
    dispatch_semaphore_t sem=dispatch_semaphore_create(0);
    __block SCShareableContent *content=nil;
    [SCShareableContent getShareableContentExcludingDesktopWindows:YES onScreenWindowsOnly:YES
        completionHandler:^(SCShareableContent *value,NSError *err){
            if(!err)content=value;
            dispatch_semaphore_signal(sem);
        }];
    return dispatch_semaphore_wait(sem,dispatch_time(DISPATCH_TIME_NOW,4*NSEC_PER_SEC))?nil:content;
}

static NSString *rootID(SCWindow *w) {
    return [NSString stringWithFormat:@"mac-%d-%u",w.owningApplication.processID,w.windowID];
}

static BOOL allowed(SCWindow *w) {
    NSString *app=w.owningApplication.applicationName;
    if(!app.length||!w.title.length||w.title.length>512||!w.isOnScreen||w.windowLayer!=0||
        w.frame.size.width<40||w.frame.size.height<40||w.frame.size.width>4096||w.frame.size.height>4096||
        w.frame.size.width*w.frame.size.height>8500000||!owner(w.owningApplication.processID))return NO;
    NSString *name=[[NSString stringWithFormat:@"%@ %@ %@",app,w.owningApplication.bundleIdentifier,w.title] lowercaseString];
    return [name rangeOfString:@"password|credential|securityagent|loginwindow|terminal|iterm|keychain|keepass|bitwarden|screen.?saver|密码|钥匙串|验证码|终端|密钥"
        options:NSRegularExpressionSearch].location==NSNotFound;
}

static SCWindow *lookup(NSString *identifier) {
    for(SCWindow *w in available().windows)
        if([rootID(w) isEqual:identifier]&&allowed(w))return w;
    return nil;
}

static NSData *image(SCWindow *w) {
    SCStreamConfiguration *cfg=[SCStreamConfiguration new];
    cfg.width=(size_t)w.frame.size.width; cfg.height=(size_t)w.frame.size.height;
    cfg.showsCursor=NO; cfg.ignoreShadowsSingleWindow=YES;
    SCContentFilter *filter=[[SCContentFilter alloc] initWithDesktopIndependentWindow:w];
    dispatch_semaphore_t sem=dispatch_semaphore_create(0);
    __block NSData *result=nil;
    [SCScreenshotManager captureImageWithFilter:filter configuration:cfg
        completionHandler:^(CGImageRef img,NSError *err){
            if(!err&&img&&CGImageGetWidth(img)==cfg.width&&CGImageGetHeight(img)==cfg.height){
                NSBitmapImageRep *rep=[[NSBitmapImageRep alloc] initWithCGImage:img];
                result=[rep representationUsingType:NSBitmapImageFileTypePNG properties:@{}];
            }
            dispatch_semaphore_signal(sem);
        }];
    if(dispatch_semaphore_wait(sem,dispatch_time(DISPATCH_TIME_NOW,6*NSEC_PER_SEC)))return nil;
    return (result.length>0&&result.length<=3200000)?result:nil;
}

static BOOL number(id value,int maximum) {
    return [value isKindOfClass:NSNumber.class] && CFGetTypeID((__bridge CFTypeRef)value)!=CFBooleanGetTypeID()
        && [value intValue]>=0 && [value intValue]<maximum && [value doubleValue]==[value intValue];
}

static BOOL dispatchAction(SCWindow *w,NSDictionary *a) {
    NSString *kind=a[@"action"];
    NSDictionary *t=a[@"target"];
    if(![t isKindOfClass:NSDictionary.class])return NO;
    CGEventRef first=NULL,second=NULL;
    BOOL keyboard=[kind isEqual:@"key_press"]||[kind isEqual:@"type_text"];
    CGPoint location=CGPointZero;
    if(keyboard){
        if(![t[@"focused"] isEqual:@YES])return NO;
        NSDictionary *codes=@{@"enter":@36,@"tab":@48,@"esc":@53,@"backspace":@51,@"left":@123,
            @"right":@124,@"up":@126,@"down":@125,@"home":@115,@"end":@119,@"space":@49};
        BOOL typing=[kind isEqual:@"type_text"];
        NSString *text=a[@"text"];
        NSNumber *code=typing?@0:codes[a[@"key"]];
        if(!code || (typing&&(![text isKindOfClass:NSString.class]||text.length<1||text.length>20||
            [text rangeOfCharacterFromSet:NSCharacterSet.controlCharacterSet].location!=NSNotFound)))return NO;
        first=CGEventCreateKeyboardEvent(NULL,code.unsignedShortValue,true);
        second=CGEventCreateKeyboardEvent(NULL,code.unsignedShortValue,false);
        if(typing&&first&&second){
            UniChar buffer[20];
            [text getCharacters:buffer range:NSMakeRange(0,text.length)];
            CGEventKeyboardSetUnicodeString(first,text.length,buffer);
            CGEventKeyboardSetUnicodeString(second,text.length,buffer);
        }
    }else{
        NSDictionary *p=t[@"point"];
        if(![p isKindOfClass:NSDictionary.class]||![p[@"space"] isEqual:@"capture_px"]||
            !number(p[@"x"],w.frame.size.width)||!number(p[@"y"],w.frame.size.height))return NO;
        location=CGPointMake(w.frame.origin.x+[p[@"x"] intValue],w.frame.origin.y+[p[@"y"] intValue]);
        if([kind isEqual:@"click"]&&[a[@"button"] isEqual:@"left"]&&[a[@"count"] isEqual:@1]){
            first=CGEventCreateMouseEvent(NULL,kCGEventLeftMouseDown,location,kCGMouseButtonLeft);
            second=CGEventCreateMouseEvent(NULL,kCGEventLeftMouseUp,location,kCGMouseButtonLeft);
        }else if([kind isEqual:@"scroll"]&&number(a[@"amount"],11)&&[a[@"amount"] intValue]>0){
            int n=[a[@"amount"] intValue];
            NSString *d=a[@"direction"];
            int x=[d isEqual:@"left"]?n:[d isEqual:@"right"]?-n:0;
            int y=[d isEqual:@"up"]?n:[d isEqual:@"down"]?-n:0;
            if(!x&&!y)return NO;
            first=CGEventCreateScrollWheelEvent(NULL,kCGScrollEventUnitLine,2,y,x);
            if(first)CGEventSetLocation(first,location);
        }else return NO;
    }
    BOOL send=first&&(second||[kind isEqual:@"scroll"])&&ready()&&focused(w,keyboard);
    if(send){
        pid_t pid=w.owningApplication.processID;
        CGEventSetFlags(first,0);
        CGEventPostToPid(pid,first);
        if(second){CGEventSetFlags(second,0);CGEventPostToPid(pid,second);}
    }
    if(first)CFRelease(first);
    if(second)CFRelease(second);
    return send;
}

// Keep AX handles here. Model-visible references are scoped to one frame.
static NSString *limited(id value) {
    if(![value isKindOfClass:NSString.class])return @"";
    NSString *s=value;
    if(s.length<=240)return s;
    NSUInteger end=240;
    if(CFStringIsSurrogateHighCharacter([s characterAtIndex:end-1]))end--;
    return [s substringToIndex:end];
}

static NSArray *controlsFor(SCWindow *w,NSMutableArray *bindings) {
    if(!focused(w,NO))return nil;
    AXUIElementRef app=AXUIElementCreateApplication(w.owningApplication.processID);
    if(!app)return nil;
    AXUIElementSetMessagingTimeout(app,0.4);
    id frame=attribute(app,kAXFocusedWindowAttribute);
    CFRelease(app);
    if(!frame||![attribute((__bridge AXUIElementRef)frame,kAXTitleAttribute) isEqual:w.title])return nil;
    NSMutableArray *queue=[NSMutableArray arrayWithObject:frame],*controls=[NSMutableArray array];
    NSTimeInterval deadline=NSProcessInfo.processInfo.systemUptime+2;
    for(NSUInteger i=0;i<queue.count&&controls.count<100;i++){
        if(NSProcessInfo.processInfo.systemUptime>deadline)return nil;
        AXUIElementRef item=(__bridge AXUIElementRef)queue[i];
        pid_t pid=0;
        if(CFGetTypeID(item)!=AXUIElementGetTypeID()||AXUIElementGetPid(item,&pid)!=kAXErrorSuccess||
           pid!=w.owningApplication.processID)continue;
        if(i>0&&![attribute(item,kAXWindowAttribute) isEqual:frame])continue;
        if([attribute(item,kAXSubroleAttribute) isEqual:@"AXSecureTextField"])continue;
        if(queue.count<160){
            CFArrayRef children=NULL;
            if(AXUIElementCopyAttributeValues(item,kAXChildrenAttribute,0,160-queue.count,&children)==kAXErrorSuccess&&children)
                [queue addObjectsFromArray:CFBridgingRelease(children)];
        }
        NSString *role=attribute(item,kAXRoleAttribute);
        BOOL button=[role isEqual:@"AXButton"];
        BOOL text=[role isEqual:@"AXTextField"]||[role isEqual:@"AXTextArea"];
        if(!button&&!text&&![role isEqual:@"AXStaticText"])continue;
        NSMutableArray *actions=[NSMutableArray array];
        if([attribute(item,kAXEnabledAttribute) isEqual:@YES]){
            Boolean canSet=false;
            if(text&&AXUIElementIsAttributeSettable(item,kAXValueAttribute,&canSet)==kAXErrorSuccess&&canSet)
                [actions addObject:@"set_text"];
            CFArrayRef names=NULL;
            if(button&&AXUIElementCopyActionNames(item,&names)==kAXErrorSuccess&&names){
                NSArray *availableActions=CFBridgingRelease(names);
                if([availableActions containsObject:@"AXPress"])[actions addObject:@"invoke"];
            }
        }
        NSString *ref=[NSString stringWithFormat:@"a%lu",(unsigned long)controls.count];
        [bindings addObject:queue[i]];
        [controls addObject:@{@"ref":ref,@"role":role,@"actions":actions,
            @"name":limited(attribute(item,kAXTitleAttribute)?:attribute(item,kAXDescriptionAttribute)),
            @"value":limited(attribute(item,kAXValueAttribute))}];
    }
    return controls.count&&focused(w,NO)?controls:nil;
}

static NSDictionary *performControl(SCWindow *w,NSArray *previous,NSArray *handles,NSDictionary *action){
    NSMutableArray *live=[NSMutableArray array];
    NSArray *current=controlsFor(w,live);
    NSDictionary *refused=@{@"status":@"refused"},*target=action[@"target"];
    if(![current isEqual:previous]||![live isEqual:handles]||![target isKindOfClass:NSDictionary.class])return refused;
    for(NSUInteger i=0;i<current.count;i++){
        NSDictionary *node=current[i];
        NSString *kind=action[@"action"];
        if(![node[@"ref"] isEqual:target[@"ref"]]||![node[@"actions"] containsObject:kind])continue;
        AXUIElementRef item=(__bridge AXUIElementRef)live[i];
        if(!ready()||!focused(w,YES))return refused;
        AXError result;
        if([kind isEqual:@"set_text"]){
            NSString *text=action[@"text"];
            if(![text isKindOfClass:NSString.class]||!text.length||text.length>1000||
                [attribute(item,kAXSubroleAttribute) isEqual:@"AXSecureTextField"])return refused;
            result=AXUIElementSetAttributeValue(item,kAXValueAttribute,(__bridge CFStringRef)text);
        }else if([kind isEqual:@"invoke"])result=AXUIElementPerformAction(item,kAXPressAction);
        else return refused;
        // A post-dispatch AX error has no safe automatic retry.
        return result==kAXErrorSuccess?@{@"status":@"dispatched"}:nil;
    }
    return refused;
}

static NSDictionary *handle(NSDictionary *q) {
    static NSArray *controls,*bindings;
    static NSString *state,*sha,*root,*title;
    static NSTimeInterval expires;
    static CGRect rect;
    static NSMutableDictionary *receipts;
    if(!receipts)receipts=[NSMutableDictionary dictionary];
    NSString *op=q[@"op"];
    if([op isEqual:@"health"])return @{@"ready":@(ready())};
    if(!ready())return nil;
    if([op isEqual:@"windows"]){
        SCShareableContent *catalog=available();
        if(!catalog)return nil;
        NSMutableArray *windows=[NSMutableArray array],*displays=[NSMutableArray array];
        for(SCDisplay *d in catalog.displays)
            [displays addObject:@{@"primary":(CGDisplayIsMain(d.displayID)?@YES:@NO),
                @"bounds":@{@"width":@(d.width),@"height":@(d.height)}}];
        for(SCWindow *w in catalog.windows){
            pid_t pid=w.owningApplication.processID;
            if(windows.count>=128)break;
            if((q[@"pid"]&&[q[@"pid"] intValue]!=pid)||!allowed(w))continue;
            [windows addObject:@{@"id":rootID(w),@"pid":@(pid),@"app":w.owningApplication.applicationName,
                @"title":w.title,@"focused":@(focused(w,NO)),@"lanes":(controlsFor(w,[NSMutableArray array])?@[@"visual",@"semantic"]:@[@"visual"])}];
        }
        return @{@"windows":windows,@"displays":displays};
    }
    if([op isEqual:@"observe"]&&[@[@"visual",@"semantic"] containsObject:q[@"lane"]]){
        state=nil; controls=nil; bindings=nil;
        SCWindow *w=lookup(q[@"root"]);
        if(!w)return nil;
        NSData *png=image(w);
        if(!png||!ready())return nil;
        state=NSUUID.UUID.UUIDString;
        sha=digest(png); root=rootID(w); title=w.title; rect=w.frame;
        expires=NSProcessInfo.processInfo.systemUptime+120;
        if([q[@"lane"] isEqual:@"semantic"]){
            NSMutableArray *live=[NSMutableArray array];
            controls=controlsFor(w,live);
            if(!controls){state=nil;return nil;}
            bindings=[live copy];
            NSData *data=[NSJSONSerialization dataWithJSONObject:controls options:NSJSONWritingSortedKeys error:NULL];
            if(!data){state=nil;return nil;}
            return @{@"state":state,@"root":root,@"lane":@"semantic",@"sha256":digest(data),@"controls":controls};
        }
        return @{@"state":state,@"root":root,@"lane":@"visual",@"sha256":sha,
            @"width":@((int)rect.size.width),@"height":@((int)rect.size.height),
            @"png":[png base64EncodedStringWithOptions:0],@"capabilities":@[@"click",@"scroll",@"key",@"type"]};
    }
    if([op isEqual:@"act"]){
        NSString *key=q[@"key"];
        NSDictionary *action=q[@"action"];
        if(![key isKindOfClass:NSString.class]||key.length<8||key.length>80||![action isKindOfClass:NSDictionary.class])return nil;
        NSString *fingerprint=digest([NSJSONSerialization dataWithJSONObject:@[q[@"state"]?:@"",action] options:NSJSONWritingSortedKeys error:NULL]);
        NSDictionary *old=receipts[key],*refused=@{@"status":@"refused"};
        if(old)return [old[@"fp"] isEqual:fingerprint]?old[@"receipt"]:refused;
        if(![state isEqual:q[@"state"]]||NSProcessInfo.processInfo.systemUptime>expires||receipts.count>=1024)return refused;
        state=nil;
        SCWindow *w=lookup(root);
        if(!w||![title isEqual:w.title]||!CGRectEqualToRect(rect,w.frame)||!focused(w,NO))return refused;
        NSData *png=image(w);
        if(!png||![sha isEqual:digest(png)])return refused;
        NSDictionary *receipt=controls?performControl(w,controls,bindings,action):
            (dispatchAction(w,action)?@{@"status":@"dispatched"}:refused);
        if(!receipt)return nil;
        receipts[key]=@{@"fp":fingerprint,@"receipt":receipt};
        return receipt;
    }
    return nil;
}

int main(void) {
    dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED,0), ^{
        char line[65538];
        while(fgets(line,sizeof(line),stdin)) @autoreleasepool {
            if(!strchr(line,'\n'))break;
            NSData *input=[NSData dataWithBytes:line length:strlen(line)];
            NSDictionary *q=[NSJSONSerialization JSONObjectWithData:input options:0 error:NULL];
            if(![q isKindOfClass:NSDictionary.class]||![q[@"id"] isKindOfClass:NSNumber.class])break;
            NSDictionary *body=handle(q);
            NSDictionary *row=@{@"id":q[@"id"],@"ok":(body?@YES:@NO),@"data":body?:@{}};
            NSData *json=[NSJSONSerialization dataWithJSONObject:row options:0 error:NULL];
            fwrite(json.bytes,1,json.length,stdout);fputc('\n',stdout);fflush(stdout);
        }
        exit(0);
    });
    dispatch_main();
}
