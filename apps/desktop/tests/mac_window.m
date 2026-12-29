// Tests only. `mac.py` loads this into its own Ottiri window with DYLD_INSERT_LIBRARIES. It takes
// one command per line from a socket in the folder $OTTIRI_DRIVE, named by its process, and gives it to this program's window as an
// event. So a test needs no permission, runs behind a locked screen and reaches no other program.
#import <Cocoa/Cocoa.h>
#import <QuartzCore/QuartzCore.h>
#import <UserNotifications/UserNotifications.h>
#import <mach/mach.h>
#import <mach/mach_vm.h>
#import <objc/runtime.h>
#import <spawn.h>
#import <sys/socket.h>
#import <sys/un.h>

static NSString *address, *board;
static NSEventModifierFlags held;
static NSPoint pointer;
static NSUInteger pressed;
static NSEvent *turned; // The wheel event that is being handled.

static NSWindow *window(void) {
  for (NSWindow *w in NSApp.windows) if (w.isVisible && w.frame.size.width > 300) return w;
  return nil;
}
static NSTimeInterval now(void) { return NSProcessInfo.processInfo.systemUptime; }

// Which of the windows has the keyboard is for the test to say.
static BOOL front;
static BOOL has_keys(id me, SEL name) { return front && me == window(); }
// Nothing is drawn while the system says that nobody sees the window.
static NSWindowOcclusionState seen(id me, SEL name) { return NSWindowOcclusionStateVisible; }
// The tests choose the size of the window, not the screen.
static NSRect as_asked(id me, SEL name, NSRect frame, NSScreen *screen) { return frame; }
// The clipboard of the user stays as it is.
static NSPasteboard *own_board(id me, SEL name) { return [NSPasteboard pasteboardWithName:board]; }
static NSPoint (*place)(id, SEL);
static NSPoint wheel_place(id me, SEL name) { return me == turned ? pointer : place(me, name); }

// The refresh of the screen, which stops while the screen is locked. Stands in for a CADisplayLink.
@interface Refresh : NSObject
@property(nonatomic) BOOL paused;
@end
@implementation Refresh { id target; SEL action; NSTimer *timer; }
- (instancetype)initWithTarget:(id)to selector:(SEL)name { if ((self = [super init])) { target = to; action = name; _paused = YES; } return self; }
- (void)addToRunLoop:(NSRunLoop *)loop forMode:(NSRunLoopMode)mode {
  __weak Refresh *me = self;
  timer = [NSTimer timerWithTimeInterval:1. / 60 repeats:YES block:^(NSTimer *t) { [me tick]; }];
  [loop addTimer:timer forMode:mode];
}
- (void)tick { if (!_paused) ((void (*)(id, SEL, id))[target methodForSelector:action])(target, action, self); }
- (void)invalidate { [timer invalidate]; }
@end
static id refresh(id me, SEL name, id target, SEL action) { return [[Refresh alloc] initWithTarget:target selector:action]; }

// The notification service of the system, for attention.py: writes every call to the file $LOG as one
// JSON line, and clicks a notification when its number appears in $CLICK. Nobody is asked or told.
static char notices[1024], clicks[1024];
@interface Said : NSObject
@property(nonatomic) id notification, request; @property(nonatomic) NSString *identifier, *actionIdentifier;
@end
@implementation Said
@end
@interface Center : NSObject
@property(nonatomic, weak) id<UNUserNotificationCenterDelegate> delegate;
@end
@implementation Center { NSMutableDictionary<NSString *, NSNumber *> *shown; int last; NSTimer *timer; }
+ (Center *)only {
  static Center *one; if (one) return one;
  one = [Center new]; one->shown = [NSMutableDictionary dictionary]; one->last = getpid() * 100; Center *me = one;
  one->timer = [NSTimer scheduledTimerWithTimeInterval:.2 repeats:YES block:^(NSTimer *t) { [me look]; }];
  return one;
}
- (void)write:(NSDictionary *)call {
  NSMutableData *line = [[NSJSONSerialization dataWithJSONObject:call options:0 error:nil] mutableCopy]; [line appendBytes:"\n" length:1];
  int to = open(notices, O_WRONLY | O_APPEND); write(to, line.bytes, line.length); close(to);
}
- (void)requestAuthorizationWithOptions:(UNAuthorizationOptions)options completionHandler:(void (^)(BOOL, NSError *))done {
  dispatch_async(dispatch_get_global_queue(0, 0), ^{ done(YES, nil); });
}
- (void)addNotificationRequest:(UNNotificationRequest *)request withCompletionHandler:(void (^)(NSError *))done {
  dispatch_async(dispatch_get_main_queue(), ^{
    self->shown[request.identifier] = @(++self->last);
    [self write:@{@"show": @(self->last), @"title": request.content.title, @"body": request.content.body, @"from": @(getpid())}];
  });
  done(nil);
}
- (void)removeDeliveredNotificationsWithIdentifiers:(NSArray<NSString *> *)names {
  for (NSString *name in names) if (shown[name]) { [self write:@{@"close": shown[name]}]; [shown removeObjectForKey:name]; }
}
- (void)look {
  int number = [NSString stringWithContentsOfFile:@(clicks) encoding:NSUTF8StringEncoding error:nil].intValue;
  for (NSString *name in shown.allKeys) if (shown[name].intValue == number) {
    [shown removeObjectForKey:name];
    Said *request = [Said new], *notification = [Said new], *response = [Said new];
    request.identifier = name; notification.request = request; response.notification = notification;
    response.actionIdentifier = UNNotificationDefaultActionIdentifier;
    [self.delegate userNotificationCenter:(id)self didReceiveNotificationResponse:(id)response withCompletionHandler:^{}];
  }
}
@end
static id center(id me, SEL name) { return [Center only]; }
static NSString *(*named)(id, SEL);
static NSString *bundle(id me, SEL name) { return me == NSBundle.mainBundle ? @"com.ottiri.test" : named(me, name); }

static void replace(Class class, SEL name, IMP with) { method_setImplementation(class_getInstanceMethod(class, name), with); }

static void mouse(NSWindow *w, NSEventType type, NSInteger clicks) {
  [w sendEvent:[NSEvent mouseEventWithType:type location:pointer modifierFlags:held timestamp:now() windowNumber:w.windowNumber
                                   context:nil eventNumber:0 clickCount:clicks pressure:pressed ? 1 : 0]];
}

static void key(NSWindow *w, NSEventType type, NSString *text, NSString *plain, unsigned short code) {
  [w sendEvent:[NSEvent keyEventWithType:type location:NSZeroPoint modifierFlags:held timestamp:now() windowNumber:w.windowNumber
                                 context:nil characters:text charactersIgnoringModifiers:plain isARepeat:NO keyCode:code]];
}

static void draw(NSWindow *w) {
  NSView *view = w.contentView;
  view.needsDisplay = YES; [view displayIfNeeded]; [view drawRect:view.bounds]; [CATransaction flush];
}

static CGImageRef picture(NSWindow *w) {
  NSMutableArray<CALayer *> *layers = [NSMutableArray arrayWithObject:w.contentView.layer];
  while (layers.count) {
    CALayer *layer = layers[0]; [layers removeObjectAtIndex:0];
    CFTypeRef contents = (__bridge CFTypeRef)layer.contents;
    if (contents && CFGetTypeID(contents) == CGImageGetTypeID()) return (CGImageRef)contents;
    if (layer.sublayers) [layers addObjectsFromArray:layer.sublayers];
  }
  return NULL;
}

// The text comes with every bit turned round, so that this search does not find itself.
static BOOL holds(NSData *turned_text) {
  const uint8_t *wanted = turned_text.bytes; NSUInteger length = turned_text.length;
  mach_vm_address_t at = 0; mach_vm_size_t size = 0;
  for (;; at += size) {
    vm_region_basic_info_data_64_t info; mach_msg_type_number_t count = VM_REGION_BASIC_INFO_COUNT_64; mach_port_t object;
    if (mach_vm_region(mach_task_self(), &at, &size, VM_REGION_BASIC_INFO_64, (vm_region_info_t)&info, &count, &object)) return NO;
    if ((info.protection & 3) != 3 || size > 1u << 30) continue;
    // A copy: another thread can give the memory back at any time.
    vm_offset_t copy; mach_msg_type_number_t got;
    if (mach_vm_read(mach_task_self(), at, size, &copy, &got)) continue;
    const uint8_t *from = (const uint8_t *)copy, *end = from + got; BOOL found = NO; uint8_t first = (uint8_t)~wanted[0];
    while (!found && (from = memchr(from, first, end - from)) && from + length <= end) {
      NSUInteger same = 1; while (same < length && from[same] == (uint8_t)~wanted[same]) same++;
      found = same == length; from++;
    }
    vm_deallocate(mach_task_self(), copy, got);
    if (found) return YES;
  }
}

// Eight words of small letters with a space between them: a Device Code, and what looks like one.
static NSString *codes(void) {
  NSMutableSet<NSString *> *all = [NSMutableSet set]; mach_vm_address_t at = 0; mach_vm_size_t size = 0;
  for (;; at += size) {
    vm_region_basic_info_data_64_t info; mach_msg_type_number_t count = VM_REGION_BASIC_INFO_COUNT_64; mach_port_t object;
    if (mach_vm_region(mach_task_self(), &at, &size, VM_REGION_BASIC_INFO_64, (vm_region_info_t)&info, &count, &object)) break;
    if ((info.protection & 3) != 3 || size > 1u << 30) continue;
    vm_offset_t copy; mach_msg_type_number_t got;
    if (mach_vm_read(mach_task_self(), at, size, &copy, &got)) continue;
    const char *from = (const char *)copy, *end = from + got;
    while (from < end) {
      const char *start = from; int words = 0, letters = 0, fits = 1;
      for (; from < end && ((*from >= 'a' && *from <= 'z') || *from == ' '); from++) {
        if (*from != ' ') { letters++; continue; }
        fits &= letters >= 3 && letters <= 9; words++; letters = 0;
      }
      if (fits && words == 7 && letters >= 3 && letters <= 9)
        [all addObject:[[NSString alloc] initWithBytes:start length:from - start encoding:NSASCIIStringEncoding]];
      from++;
    }
    vm_deallocate(mach_task_self(), copy, got);
  }
  return [all.allObjects componentsJoinedByString:@"|"];
}

static NSData *data(NSString *text) { return [[NSData alloc] initWithBase64EncodedString:text options:0]; }
static NSString *string(NSString *text) { return [[NSString alloc] initWithData:data(text) encoding:NSUTF8StringEncoding]; }

// What this window opens on the desktop goes to the program $OTTIRI_OPENER instead.
static char opener[1024];
static int spawned(pid_t *pid, const char *file, const posix_spawn_file_actions_t *actions, const posix_spawnattr_t *how, char *const words[], char *const environment[]) {
  return posix_spawnp(pid, opener[0] && !strcmp(file, "/usr/bin/open") ? opener : file, actions, how, words, environment);
}
// An update puts the new program in the place of this one, which then is still the window of the test.
static pid_t own; static char library[1024], drive[1024];
static int replaced(const char *file, char *const words[]) {
  if (own != getpid()) return execvp(file, words); // The start of another program, after a fork.
  setenv("DYLD_INSERT_LIBRARIES", library, 1); setenv("OTTIRI_DRIVE", drive, 1);
  int result = execvp(file, words);
  int why = errno; unsetenv("DYLD_INSERT_LIBRARIES"); unsetenv("OTTIRI_DRIVE"); errno = why;
  return result;
}
__attribute__((used, section("__DATA,__interpose"))) static struct { const void *mine, *theirs; } instead[] = {{spawned, posix_spawnp}, {replaced, execvp}};

static void spoken(id from, NSWindow *w, NSMutableArray *all) {
  for (id<NSAccessibility> one in [from accessibilityChildren]) {
    NSRect at = [w.contentView convertRect:[w convertRectFromScreen:one.accessibilityFrame] fromView:nil];
    id value = one.accessibilityValue, name = one.accessibilityLabel ?: one.accessibilityTitle; NSRange caret = NSMakeRange(0, 0);
    if ([one.accessibilityRole isEqual:NSAccessibilityTextAreaRole]) caret = one.accessibilitySelectedTextRange;
    [all addObject:@[one.accessibilityRole ?: @"", name ?: @"", [value description] ?: @"", @[@(at.origin.x), @(at.origin.y), @(at.size.width), @(at.size.height)], @(caret.location), @(caret.length)]];
    spoken(one, w, all);
  }
}

static NSString *run(NSString *line) {
  NSArray<NSString *> *word = [line componentsSeparatedByString:@" "]; NSString *what = word[0];
  if ([what isEqual:@"clipboard"]) return [[[NSPasteboard pasteboardWithName:board] dataForType:NSPasteboardTypeString] base64EncodedStringWithOptions:0] ?: @"";
  if ([what isEqual:@"copy"]) { // the type, then the content
    NSPasteboard *to = [NSPasteboard pasteboardWithName:board]; [to clearContents];
    [to setData:data(word[2]) forType:word[1]]; return @"";
  }
  NSWindow *w = window();
  if ([what isEqual:@"window"]) return w ? @"yes" : @"";
  if (!w) return @"no window";
  if ([what isEqual:@"shape"]) return [NSString stringWithFormat:@"%.0fx%.0f", w.contentView.frame.size.width, w.contentView.frame.size.height];
  if ([what isEqual:@"size"]) { [w setContentSize:NSMakeSize(word[1].doubleValue, word[2].doubleValue)]; draw(w); }
  else if ([what isEqual:@"focus"] || [what isEqual:@"leave"]) {
    BOOL on = [what isEqual:@"focus"]; NSString *name = on ? NSWindowDidBecomeKeyNotification : NSWindowDidResignKeyNotification;
    front = on; [NSNotificationCenter.defaultCenter postNotificationName:name object:w];
    [NSNotificationCenter.defaultCenter postNotificationName:NSWindowDidChangeOcclusionStateNotification object:w];
  } else if ([what isEqual:@"move"]) {
    pointer = NSMakePoint(word[1].doubleValue, w.contentView.frame.size.height - word[2].doubleValue);
    mouse(w, pressed & 1 ? NSEventTypeLeftMouseDragged : pressed & 2 ? NSEventTypeRightMouseDragged : NSEventTypeMouseMoved, 0);
  } else if ([what isEqual:@"down"] || [what isEqual:@"up"]) {
    BOOL down = [what isEqual:@"down"]; int button = word[1].intValue; // As in X11: 1 left, 2 middle, 3 right.
    NSUInteger bit = button == 1 ? 1 : button == 3 ? 2 : 4; pressed = down ? pressed | bit : pressed & ~bit;
    if (button == 1) { mouse(w, down ? NSEventTypeLeftMouseDown : NSEventTypeLeftMouseUp, 1); return @""; }
    // Only such an event knows its button.
    BOOL right = button == 3; NSView *view = w.contentView;
    CGEventType type = right ? (down ? kCGEventRightMouseDown : kCGEventRightMouseUp) : (down ? kCGEventOtherMouseDown : kCGEventOtherMouseUp);
    CGEventRef raw = CGEventCreateMouseEvent(NULL, type, CGPointZero, right ? kCGMouseButtonRight : kCGMouseButtonCenter);
    CGEventSetFlags(raw, (CGEventFlags)held);
    turned = [NSEvent eventWithCGEvent:raw]; CFRelease(raw);
    if (right) down ? [view rightMouseDown:turned] : [view rightMouseUp:turned];
    else down ? [view otherMouseDown:turned] : [view otherMouseUp:turned];
    turned = nil;
  } else if ([what isEqual:@"wheel"]) { // lines, up is positive
    CGEventRef raw = CGEventCreateScrollWheelEvent(NULL, kCGScrollEventUnitLine, 2, word[1].intValue, 0);
    CGEventSetFlags(raw, (CGEventFlags)held);
    turned = [NSEvent eventWithCGEvent:raw]; CFRelease(raw);
    [w.contentView scrollWheel:turned]; turned = nil;
  } else if ([what isEqual:@"hold"]) { // all modifiers that are down now, and the key that changed
    held = strtoul(word[1].UTF8String, NULL, 10);
    key(w, NSEventTypeFlagsChanged, @"", @"", (unsigned short)word[2].intValue);
  } else if ([what isEqual:@"press"] || [what isEqual:@"release"]) // text, text without modifiers, number of the key
    key(w, [what isEqual:@"press"] ? NSEventTypeKeyDown : NSEventTypeKeyUp, string(word[1]), string(word[2]), (unsigned short)word[3].intValue);
  else if ([what isEqual:@"spoken"]) { // what a screen reader learns: role, name, text, place
    NSMutableArray *all = [NSMutableArray array]; spoken(w.contentView, w, all);
    return [[NSJSONSerialization dataWithJSONObject:all options:0 error:nil] base64EncodedStringWithOptions:0];
  } else if ([what isEqual:@"shot"]) {
    draw(w); CGImageRef image = picture(w); if (!image) return @"no picture";
    NSBitmapImageRep *bits = [[NSBitmapImageRep alloc] initWithCGImage:image];
    [[bits representationUsingType:NSBitmapImageFileTypePNG properties:@{}] writeToFile:string(word[1]) atomically:YES];
  } else if ([what isEqual:@"ink"]) { // how many pixels of an area are bright in green, as on a screen of one pixel per point
    draw(w); CGImageRef image = picture(w); if (!image) return @"no picture";
    int width = word[3].intValue, height = word[4].intValue; double scale = CGImageGetWidth(image) / w.contentView.frame.size.width;
    CGImageRef part = CGImageCreateWithImageInRect(image, CGRectMake(word[1].doubleValue * scale, word[2].doubleValue * scale, width * scale, height * scale));
    NSMutableData *room = [NSMutableData dataWithLength:width * height * 4]; CGColorSpaceRef space = CGColorSpaceCreateDeviceRGB();
    CGContextRef to = CGBitmapContextCreate(room.mutableBytes, width, height, 8, width * 4, space, (CGBitmapInfo)kCGImageAlphaNoneSkipLast);
    CGContextDrawImage(to, CGRectMake(0, 0, width, height), part); CGContextRelease(to); CGColorSpaceRelease(space); CGImageRelease(part);
    int bright = 0; const uint8_t *all = room.bytes; for (int i = 0; i < width * height; i++) bright += all[i * 4 + 1] > 150;
    return @(bright).stringValue;
  } else if ([what isEqual:@"close"]) dispatch_async(dispatch_get_main_queue(), ^{ [w performClose:nil]; });
  else return @"unknown command";
  return @"";
}

static void serve(void) {
  struct sockaddr_un to = {.sun_family = AF_UNIX}; strlcpy(to.sun_path, address.fileSystemRepresentation, sizeof to.sun_path);
  int door = socket(AF_UNIX, SOCK_STREAM, 0); unlink(to.sun_path);
  if (bind(door, (struct sockaddr *)&to, sizeof to) || listen(door, 4)) { perror("mac_window"); return; }
  fcntl(door, F_SETFD, FD_CLOEXEC);
  for (int link; (link = accept(door, NULL, NULL)) >= 0; ) {
    fcntl(link, F_SETFD, FD_CLOEXEC); int quiet = 1; setsockopt(link, SOL_SOCKET, SO_NOSIGPIPE, &quiet, sizeof quiet);
    FILE *from = fdopen(link, "r"); char *line = NULL; size_t room = 0; ssize_t length;
    while ((length = getline(&line, &room, from)) > 0) @autoreleasepool {
      NSString *asked = [[NSString alloc] initWithBytes:line length:length - 1 encoding:NSUTF8StringEncoding];
      __block NSString *answer;
      if ([asked hasPrefix:@"holds "]) answer = holds(data([asked substringFromIndex:6])) ? @"yes" : @"";
      else if ([asked isEqual:@"codes"]) answer = codes();
      else dispatch_sync(dispatch_get_main_queue(), ^{ answer = run(asked); });
      NSData *out = [[answer stringByAppendingString:@"\n"] dataUsingEncoding:NSUTF8StringEncoding];
      if (write(link, out.bytes, out.length) < 0) break;
    }
    free(line); fclose(from);
  }
}

__attribute__((constructor)) static void begin(void) {
  // Not for the Host and the programs that this one starts.
  strlcpy(library, getenv("DYLD_INSERT_LIBRARIES") ?: "", sizeof library); unsetenv("DYLD_INSERT_LIBRARIES");
  const char *at = getenv("OTTIRI_DRIVE");
  if (!at || strcmp(getprogname(), "ottiri")) { unsetenv("OTTIRI_DRIVE"); return; }
  own = getpid(); strlcpy(drive, at, sizeof drive);
  strlcpy(opener, getenv("OTTIRI_OPENER") ?: "", sizeof opener);
  address = [NSString stringWithFormat:@"%s/%d", at, getpid()];
  board = [@"ottiri-test-" stringByAppendingString:@(at).stringByDeletingLastPathComponent.lastPathComponent]; unsetenv("OTTIRI_DRIVE");
  replace(NSWindow.class, @selector(isKeyWindow), (IMP)has_keys);
  replace(NSWindow.class, @selector(occlusionState), (IMP)seen);
  replace(NSWindow.class, @selector(constrainFrameRect:toScreen:), (IMP)as_asked);
  replace(NSView.class, @selector(displayLinkWithTarget:selector:), (IMP)refresh);
  if (getenv("LOG") && getenv("CLICK")) {
    strlcpy(notices, getenv("LOG"), sizeof notices); strlcpy(clicks, getenv("CLICK"), sizeof clicks);
    replace(object_getClass(UNUserNotificationCenter.class), @selector(currentNotificationCenter), (IMP)center);
    Method identifier = class_getInstanceMethod(NSBundle.class, @selector(bundleIdentifier));
    named = (NSString *(*)(id, SEL))method_getImplementation(identifier); method_setImplementation(identifier, (IMP)bundle);
  }
  replace(object_getClass(NSPasteboard.class), @selector(generalPasteboard), (IMP)own_board);
  Method location = class_getInstanceMethod(NSEvent.class, @selector(locationInWindow));
  place = (NSPoint (*)(id, SEL))method_getImplementation(location); method_setImplementation(location, (IMP)wheel_place);
  [NSThread detachNewThreadWithBlock:^{ serve(); }];
}
