#import <AVFoundation/AVFoundation.h>
#import <AppKit/AppKit.h>
#import <ApplicationServices/ApplicationServices.h>
#import <Carbon/Carbon.h>
#import <CoreGraphics/CoreGraphics.h>
#import <CoreMedia/CoreMedia.h>
#import <Foundation/Foundation.h>
#import <ImageIO/ImageIO.h>
#import <QuartzCore/QuartzCore.h>
#import <UniformTypeIdentifiers/UniformTypeIdentifiers.h>
#import <objc/message.h>
#import <objc/runtime.h>
#include <fcntl.h>
#include <malloc/malloc.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/stat.h>
#include <unistd.h>

/// Disables macOS heuristic AutoFill for this process only (does NOT modify user global defaults),
/// preventing macOS 14–26 from spawning the 12+ MiB companion "AutoFill (Cliply)" XPC process
/// whenever the clipboard search input receives focus.
void cliply_disable_autofill(void) {
    @autoreleasepool {
        [[NSUserDefaults standardUserDefaults] registerDefaults:@{
            @"NSAutoFillHeuristicControllerEnabled" : @NO,
            @"NSAutoFillRequiresTextContentTypeForOneTimeCodeOnMac" : @YES,
        }];
    }
}

/// Hints macOS malloc zones to return free empty pages (`MALLOC_SMALL (empty)`, etc.) back to the OS.
void cliply_release_memory_pressure(void) {
    malloc_zone_pressure_relief(NULL, 0);
}

static void cliply_write_str(char *buf, size_t cap, NSString *str) {
    if (!buf || cap == 0) {
        return;
    }
    const char *utf8 = str ? [str UTF8String] : "";
    if (!utf8) {
        utf8 = "";
    }
    size_t len = strlen(utf8);
    if (len >= cap) {
        len = cap - 1;
    }
    memcpy(buf, utf8, len);
    buf[len] = '\0';
}

void cliply_free_buffer(uint8_t *ptr) {
    if (ptr) {
        free(ptr);
    }
}

/// Checks macOS Accessibility permission without prompting repeatedly.
int cliply_ax_is_trusted(void) {
    return AXIsProcessTrusted() ? 1 : 0;
}

/// Prompts once via system options dictionary (does not loop).
int cliply_ax_request_trust(void) {
    NSDictionary *opts = @{(__bridge id)kAXTrustedCheckOptionPrompt : @YES};
    return AXIsProcessTrustedWithOptions((__bridge CFDictionaryRef)opts) ? 1 : 0;
}

/// Attempts to query the screen-space origin (top-left CG coords) of the active
/// text caret via the Accessibility API. Returns 1 on success, 0 on fallback.
int cliply_ax_caret_point(double *out_x, double *out_y) {
    if (!out_x || !out_y) {
        return 0;
    }
    if (!AXIsProcessTrusted()) {
        return 0;
    }
    @autoreleasepool {
        AXUIElementRef system = AXUIElementCreateSystemWide();
        if (!system) {
            return 0;
        }
        CFTypeRef focusedVal = NULL;
        AXError err = AXUIElementCopyAttributeValue(system, kAXFocusedUIElementAttribute, &focusedVal);
        CFRelease(system);
        if (err != kAXErrorSuccess || !focusedVal) {
            return 0;
        }
        AXUIElementRef focused = (AXUIElementRef)focusedVal;
        int ok = 0;

        CFTypeRef rangeVal = NULL;
        if (AXUIElementCopyAttributeValue(focused, kAXSelectedTextRangeAttribute, &rangeVal) == kAXErrorSuccess && rangeVal) {
            CFTypeRef boundsVal = NULL;
            if (AXUIElementCopyParameterizedAttributeValue(
                    focused,
                    kAXBoundsForRangeParameterizedAttribute,
                    rangeVal,
                    &boundsVal) == kAXErrorSuccess && boundsVal) {
                CGRect rect = CGRectZero;
                if (AXValueGetType((AXValueRef)boundsVal) == kAXValueTypeCGRect &&
                    AXValueGetValue((AXValueRef)boundsVal, kAXValueTypeCGRect, &rect)) {
                    if (isfinite(rect.origin.x) && isfinite(rect.origin.y) &&
                        (rect.origin.x != 0.0 || rect.origin.y != 0.0)) {
                        *out_x = rect.origin.x;
                        *out_y = rect.origin.y + rect.size.height;
                        ok = 1;
                    }
                }
                CFRelease(boundsVal);
            }
            CFRelease(rangeVal);
        }
        CFRelease(focused);
        return ok;
    }
}

/// Posts a synthetic Cmd+V keystroke via Quartz Event Services.
int cliply_post_cmd_v(void) {
    if (!AXIsProcessTrusted()) {
        return 0;
    }
    CGEventSourceRef source = CGEventSourceCreate(kCGEventSourceStateHIDSystemState);
    if (!source) {
        return 0;
    }
    // Virtual keycode 9 is 'V' on ANSI/ISO US macOS keyboard layouts.
    CGEventRef down = CGEventCreateKeyboardEvent(source, (CGKeyCode)kVK_ANSI_V, true);
    CGEventRef up = CGEventCreateKeyboardEvent(source, (CGKeyCode)kVK_ANSI_V, false);
    if (!down || !up) {
        if (down) CFRelease(down);
        if (up) CFRelease(up);
        CFRelease(source);
        return 0;
    }
    CGEventSetFlags(down, kCGEventFlagMaskCommand);
    CGEventSetFlags(up, kCGEventFlagMaskCommand);
    CGEventPost(kCGHIDEventTap, down);
    CGEventPost(kCGHIDEventTap, up);
    CFRelease(down);
    CFRelease(up);
    CFRelease(source);
    return 1;
}

/// Encodes a CGImage to PNG bytes allocated with malloc.
static int cliply_cgimage_to_png(CGImageRef image, uint8_t **out_png, size_t *out_len, uint32_t *out_w, uint32_t *out_h) {
    if (!image || !out_png || !out_len) {
        return -1;
    }
    NSMutableData *data = [NSMutableData data];
    CFStringRef uti = (__bridge CFStringRef)UTTypePNG.identifier;
    CGImageDestinationRef dest = CGImageDestinationCreateWithData((__bridge CFMutableDataRef)data, uti, 1, NULL);
    if (!dest) {
        return -1;
    }
    CGImageDestinationAddImage(dest, image, NULL);
    BOOL finalized = CGImageDestinationFinalize(dest);
    CFRelease(dest);
    if (!finalized || data.length == 0) {
        return -1;
    }
    uint8_t *buf = (uint8_t *)malloc(data.length);
    if (!buf) {
        return -1;
    }
    memcpy(buf, data.bytes, data.length);
    *out_png = buf;
    *out_len = data.length;
    if (out_w) *out_w = (uint32_t)CGImageGetWidth(image);
    if (out_h) *out_h = (uint32_t)CGImageGetHeight(image);
    return 0;
}

/// Downsamples encoded image bytes directly through ImageIO without decoding the
/// full-resolution image into memory.
int cliply_imageio_make_thumbnail(
    const uint8_t *bytes,
    size_t len,
    uint32_t max_px,
    uint8_t **out_png,
    size_t *out_len,
    uint32_t *out_w,
    uint32_t *out_h
) {
    if (!bytes || len == 0 || max_px == 0 || !out_png || !out_len) {
        return -1;
    }
    @autoreleasepool {
        CFDataRef cfData = CFDataCreateWithBytesNoCopy(kCFAllocatorDefault, bytes, (CFIndex)len, kCFAllocatorNull);
        if (!cfData) {
            return -1;
        }
        NSDictionary *srcOpts = @{(__bridge id)kCGImageSourceShouldCache : @NO};
        CGImageSourceRef src = CGImageSourceCreateWithData(cfData, (__bridge CFDictionaryRef)srcOpts);
        CFRelease(cfData);
        if (!src) {
            return -1;
        }
        NSDictionary *thumbOpts = @{
            (__bridge id)kCGImageSourceCreateThumbnailFromImageAlways : @YES,
            (__bridge id)kCGImageSourceCreateThumbnailWithTransform : @YES,
            (__bridge id)kCGImageSourceShouldCacheImmediately : @NO,
            (__bridge id)kCGImageSourceShouldCache : @NO,
            (__bridge id)kCGImageSourceThumbnailMaxPixelSize : @(max_px),
        };
        CGImageRef thumb = CGImageSourceCreateThumbnailAtIndex(src, 0, (__bridge CFDictionaryRef)thumbOpts);
        CFRelease(src);
        if (!thumb) {
            return -1;
        }
        int rc = cliply_cgimage_to_png(thumb, out_png, out_len, out_w, out_h);
        CGImageRelease(thumb);
        return rc;
    }
}

/// Downsamples an image file directly from disk via `CGImageSourceCreateWithURL`, avoiding
/// loading the entire full-resolution compressed PNG file into Rust heap memory.
int cliply_imageio_make_thumbnail_from_file(
    const char *path,
    uint32_t max_px,
    uint8_t **out_png,
    size_t *out_len,
    uint32_t *out_w,
    uint32_t *out_h
) {
    if (!path || path[0] == '\0' || max_px == 0 || !out_png || !out_len) {
        return -1;
    }
    @autoreleasepool {
        NSString *nsPath = [NSString stringWithUTF8String:path];
        if (!nsPath) {
            return -1;
        }
        NSURL *url = [NSURL fileURLWithPath:nsPath];
        if (!url) {
            return -1;
        }
        NSDictionary *srcOpts = @{(__bridge id)kCGImageSourceShouldCache : @NO};
        CGImageSourceRef src = CGImageSourceCreateWithURL((__bridge CFURLRef)url, (__bridge CFDictionaryRef)srcOpts);
        if (!src) {
            return -1;
        }
        NSDictionary *thumbOpts = @{
            (__bridge id)kCGImageSourceCreateThumbnailFromImageAlways : @YES,
            (__bridge id)kCGImageSourceCreateThumbnailWithTransform : @YES,
            (__bridge id)kCGImageSourceShouldCacheImmediately : @NO,
            (__bridge id)kCGImageSourceShouldCache : @NO,
            (__bridge id)kCGImageSourceThumbnailMaxPixelSize : @(max_px),
        };
        CGImageRef thumb = CGImageSourceCreateThumbnailAtIndex(src, 0, (__bridge CFDictionaryRef)thumbOpts);
        CFRelease(src);
        if (!thumb) {
            return -1;
        }
        int rc = cliply_cgimage_to_png(thumb, out_png, out_len, out_w, out_h);
        CGImageRelease(thumb);
        return rc;
    }
}

/// Inspects encoded image dimensions without decoding pixel data.
int cliply_imageio_image_size(const uint8_t *bytes, size_t len, uint32_t *out_w, uint32_t *out_h) {
    if (!bytes || len == 0 || !out_w || !out_h) {
        return -1;
    }
    @autoreleasepool {
        CFDataRef cfData = CFDataCreateWithBytesNoCopy(kCFAllocatorDefault, bytes, (CFIndex)len, kCFAllocatorNull);
        if (!cfData) {
            return -1;
        }
        NSDictionary *srcOpts = @{(__bridge id)kCGImageSourceShouldCache : @NO};
        CGImageSourceRef src = CGImageSourceCreateWithData(cfData, (__bridge CFDictionaryRef)srcOpts);
        CFRelease(cfData);
        if (!src) {
            return -1;
        }
        CFDictionaryRef props = CGImageSourceCopyPropertiesAtIndex(src, 0, NULL);
        CFRelease(src);
        if (!props) {
            return -1;
        }
        NSNumber *w = ((__bridge NSDictionary *)props)[(__bridge id)kCGImagePropertyPixelWidth];
        NSNumber *h = ((__bridge NSDictionary *)props)[(__bridge id)kCGImagePropertyPixelHeight];
        int ok = (w && h && w.intValue > 0 && h.intValue > 0) ? 0 : -1;
        if (ok == 0) {
            *out_w = (uint32_t)w.unsignedIntValue;
            *out_h = (uint32_t)h.unsignedIntValue;
        }
        CFRelease(props);
        return ok;
    }
}

/// Normalizes TIFF or other ImageIO-supported clipboard image data into PNG.
int cliply_imageio_convert_to_png(
    const uint8_t *bytes,
    size_t len,
    uint32_t max_dim,
    uint8_t **out_png,
    size_t *out_len,
    uint32_t *out_w,
    uint32_t *out_h
) {
    if (!bytes || len == 0 || !out_png || !out_len) {
        return -1;
    }
    @autoreleasepool {
        uint32_t w = 0, h = 0;
        if (cliply_imageio_image_size(bytes, len, &w, &h) != 0) {
            return -1;
        }
        if (w == 0 || h == 0 || (max_dim > 0 && (w > max_dim || h > max_dim))) {
            return -2;
        }
        CFDataRef cfData = CFDataCreateWithBytesNoCopy(kCFAllocatorDefault, bytes, (CFIndex)len, kCFAllocatorNull);
        if (!cfData) {
            return -1;
        }
        NSDictionary *srcOpts = @{(__bridge id)kCGImageSourceShouldCache : @NO};
        CGImageSourceRef src = CGImageSourceCreateWithData(cfData, (__bridge CFDictionaryRef)srcOpts);
        CFRelease(cfData);
        if (!src) {
            return -1;
        }
        NSDictionary *opts = @{(__bridge id)kCGImageSourceShouldCache : @NO};
        CGImageRef img = CGImageSourceCreateImageAtIndex(src, 0, (__bridge CFDictionaryRef)opts);
        CFRelease(src);
        if (!img) {
            return -1;
        }
        int rc = cliply_cgimage_to_png(img, out_png, out_len, out_w, out_h);
        CGImageRelease(img);
        return rc;
    }
}

/// Swizzles acceptsFirstMouse: on the winit view class so clicking the picker
/// works immediately on the first click.
static BOOL cliply_accepts_first_mouse(id self, SEL _cmd, NSEvent *event) {
    (void)self;
    (void)_cmd;
    (void)event;
    return YES;
}

void cliply_enable_first_mouse(void *ns_view_ptr) {
    if (!ns_view_ptr) {
        return;
    }
    NSView *view = (__bridge NSView *)ns_view_ptr;
    Class cls = [view class];
    SEL sel = @selector(acceptsFirstMouse:);
    static const void *kKey = &kKey;
    if (objc_getAssociatedObject(cls, kKey) != nil) {
        return;
    }
    if (!class_addMethod(cls, sel, (IMP)cliply_accepts_first_mouse, "c@:@")) {
        class_replaceMethod(cls, sel, (IMP)cliply_accepts_first_mouse, "c@:@");
    }
    objc_setAssociatedObject(cls, kKey, @YES, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
}

/// Presents a native save panel for PNG export. Returns 1 when a path is chosen.
int cliply_save_png_panel(const char *default_name, char *out_path, size_t out_cap) {
    if (!out_path || out_cap == 0) {
        return 0;
    }
    @autoreleasepool {
        NSSavePanel *panel = [NSSavePanel savePanel];
        panel.canCreateDirectories = YES;
        if (@available(macOS 11.0, *)) {
            panel.allowedContentTypes = @[UTTypePNG];
        }
        if (default_name && default_name[0] != '\0') {
            panel.nameFieldStringValue = [NSString stringWithUTF8String:default_name];
        } else {
            panel.nameFieldStringValue = @"cliply-image.png";
        }
        NSModalResponse resp = [panel runModal];
        if (resp == NSModalResponseOK && panel.URL.path) {
            cliply_write_str(out_path, out_cap, panel.URL.path);
            return 1;
        }
        return 0;
    }
}

/// Reveals a file in Finder without touching the source file.
int cliply_reveal_in_finder(const char *path) {
    if (!path || path[0] == '\0') {
        return 0;
    }
    @autoreleasepool {
        NSString *nsPath = [NSString stringWithUTF8String:path];
        if (!nsPath) {
            return 0;
        }
        NSURL *url = [NSURL fileURLWithPath:nsPath];
        if (!url) {
            return 0;
        }
        [[NSWorkspace sharedWorkspace] activateFileViewerSelectingURLs:@[url]];
        return 1;
    }
}

/// Opens a folder or file with the default macOS handler.
int cliply_open_path(const char *path) {
    if (!path || path[0] == '\0') {
        return 0;
    }
    @autoreleasepool {
        NSString *nsPath = [NSString stringWithUTF8String:path];
        if (!nsPath) {
            return 0;
        }
        NSURL *url = [NSURL fileURLWithPath:nsPath];
        return url && [[NSWorkspace sharedWorkspace] openURL:url] ? 1 : 0;
    }
}

/// Centers a picker window in the upper-center (Spotlight/Raycast style) of the display
/// containing `(anchor_x, anchor_y)` in top-left CG screen coordinates.
void cliply_center_picker_origin(
    double anchor_x,
    double anchor_y,
    double win_w,
    double win_h,
    double *out_x,
    double *out_y
) {
    if (!out_x || !out_y) {
        return;
    }
    @autoreleasepool {
        NSScreen *primary = [NSScreen screens].firstObject;
        double primary_h = primary ? primary.frame.size.height : 900.0;

        NSPoint akPoint = NSMakePoint(anchor_x, primary_h - anchor_y);
        NSScreen *target = nil;
        for (NSScreen *screen in [NSScreen screens]) {
            if (NSPointInRect(akPoint, screen.frame)) {
                target = screen;
                break;
            }
        }
        if (!target) {
            target = [NSScreen mainScreen] ?: primary;
        }
        if (!target) {
            *out_x = 320.0;
            *out_y = 140.0;
            return;
        }
        NSRect vis = target.visibleFrame;
        double vis_left = vis.origin.x;
        double vis_right = vis.origin.x + vis.size.width;
        double vis_top_cg = primary_h - (vis.origin.y + vis.size.height);
        double vis_bottom_cg = primary_h - vis.origin.y;
        double margin = 12.0;

        double x = vis_left + (vis.size.width - win_w) * 0.5;
        double y = vis_top_cg + fmax(24.0, (vis.size.height - win_h) * 0.20);
        if (x + win_w > vis_right - margin) {
            x = vis_right - win_w - margin;
        }
        if (x < vis_left + margin) {
            x = vis_left + margin;
        }
        if (y + win_h > vis_bottom_cg - margin) {
            y = vis_bottom_cg - win_h - margin;
        }
        if (y < vis_top_cg + margin) {
            y = vis_top_cg + margin;
        }
        *out_x = x;
        *out_y = y;
    }
}

/// Clamps an existing picker origin (top-left CG screen coordinates) onto the visible
/// frame of its display so a user-dragged position never gets lost off-screen.
void cliply_clamp_picker_origin(
    double origin_x,
    double origin_y,
    double win_w,
    double win_h,
    double *out_x,
    double *out_y
) {
    if (!out_x || !out_y) {
        return;
    }
    @autoreleasepool {
        NSScreen *primary = [NSScreen screens].firstObject;
        double primary_h = primary ? primary.frame.size.height : 900.0;

        // Match screen using the window center so near-edge drags stay on their display.
        NSPoint akCenter = NSMakePoint(origin_x + win_w * 0.5, primary_h - (origin_y + win_h * 0.5));
        NSScreen *target = nil;
        for (NSScreen *screen in [NSScreen screens]) {
            if (NSPointInRect(akCenter, screen.frame)) {
                target = screen;
                break;
            }
        }
        if (!target) {
            target = [NSScreen mainScreen] ?: primary;
        }
        if (!target) {
            *out_x = origin_x;
            *out_y = origin_y;
            return;
        }
        NSRect vis = target.visibleFrame;
        double vis_left = vis.origin.x;
        double vis_right = vis.origin.x + vis.size.width;
        double vis_top_cg = primary_h - (vis.origin.y + vis.size.height);
        double vis_bottom_cg = primary_h - vis.origin.y;
        double margin = 12.0;

        double x = origin_x;
        double y = origin_y;
        if (x + win_w > vis_right - margin) {
            x = vis_right - win_w - margin;
        }
        if (x < vis_left + margin) {
            x = vis_left + margin;
        }
        if (y + win_h > vis_bottom_cg - margin) {
            y = vis_bottom_cg - win_h - margin;
        }
        if (y < vis_top_cg + margin) {
            y = vis_top_cg + margin;
        }
        *out_x = x;
        *out_y = y;
    }
}

/// Reads the current window top-left origin in CG screen coordinates. Returns 1 on success.
int cliply_window_origin_top_left(void *ns_view_ptr, double *out_x, double *out_y) {
    if (!ns_view_ptr || !out_x || !out_y) {
        return 0;
    }
    @autoreleasepool {
        NSView *view = (__bridge NSView *)ns_view_ptr;
        NSWindow *window = [view window];
        if (!window) {
            return 0;
        }
        NSScreen *primary = [NSScreen screens].firstObject;
        double primary_h = primary ? primary.frame.size.height : 900.0;
        NSRect frame = window.frame;
        *out_x = frame.origin.x;
        *out_y = primary_h - (frame.origin.y + frame.size.height);
        return 1;
    }
}

/// Lazy pasteboard image provider that holds a read-only file descriptor (`blobFd`) to the PNG blob.
/// Holding an open read-only fd keeps RAM at ~0 bytes while guaranteeing POSIX delivery even if
/// the user clears clipboard history (unlinking the path) before the first paste occurs.
@interface CliplyLazyImageProvider : NSObject <NSPasteboardItemDataProvider>
@property (nonatomic, copy) NSString *blobPath;
@property (nonatomic, assign) int blobFd;
@end

static CliplyLazyImageProvider *g_active_lazy_provider = nil;

@implementation CliplyLazyImageProvider

- (instancetype)init {
    self = [super init];
    if (self) {
        _blobFd = -1;
    }
    return self;
}

- (void)closeFd {
    @synchronized(self) {
        if (_blobFd >= 0) {
            close(_blobFd);
            _blobFd = -1;
        }
    }
}

- (void)dealloc {
    [self closeFd];
}

- (NSData *)mappedBlobData {
    int fd = -1;
    @synchronized(self) {
        fd = _blobFd;
    }
    if (fd >= 0) {
        struct stat st;
        if (fstat(fd, &st) == 0 && st.st_size > 0) {
            size_t size = (size_t)st.st_size;
            void *mapped = mmap(NULL, size, PROT_READ, MAP_PRIVATE, fd, 0);
            if (mapped != MAP_FAILED) {
                return [[NSData alloc] initWithBytesNoCopy:mapped
                                                    length:size
                                               deallocator:^(void *bytes, NSUInteger length) {
                                                   munmap(bytes, length);
                                               }];
            }
        }
    }
    if (self.blobPath) {
        return [NSData dataWithContentsOfFile:self.blobPath options:NSDataReadingMappedIfSafe error:nil];
    }
    return nil;
}

- (void)pasteboard:(NSPasteboard *)pasteboard item:(NSPasteboardItem *)item provideDataForType:(NSPasteboardType)type {
    (void)pasteboard;
    @autoreleasepool {
        NSData *blobData = [self mappedBlobData];
        if (!blobData || blobData.length == 0) {
            return;
        }
        if ([type isEqualToString:@"com.compuserve.gif"]) {
            [item setData:blobData forType:@"com.compuserve.gif"];
            return;
        }
        if ([type isEqualToString:NSPasteboardTypePNG]) {
            [item setData:blobData forType:NSPasteboardTypePNG];
            return;
        }
        if ([type isEqualToString:NSPasteboardTypeTIFF]) {
            NSDictionary *srcOpts = @{(__bridge id)kCGImageSourceShouldCache : @NO};
            CGImageSourceRef src = CGImageSourceCreateWithData((__bridge CFDataRef)blobData, (__bridge CFDictionaryRef)srcOpts);
            if (!src) {
                return;
            }
            CGImageRef img = CGImageSourceCreateImageAtIndex(src, 0, (__bridge CFDictionaryRef)srcOpts);
            CFRelease(src);
            if (!img) {
                return;
            }
            NSMutableData *tiffData = [NSMutableData data];
            CFStringRef tiffUti = (__bridge CFStringRef)UTTypeTIFF.identifier;
            CGImageDestinationRef dest = CGImageDestinationCreateWithData((__bridge CFMutableDataRef)tiffData, tiffUti, 1, NULL);
            if (dest) {
                CGImageDestinationAddImage(dest, img, NULL);
                if (CGImageDestinationFinalize(dest) && tiffData.length > 0) {
                    [item setData:tiffData forType:NSPasteboardTypeTIFF];
                }
                CFRelease(dest);
            }
            CGImageRelease(img);
        }
    }
}

- (void)pasteboardFinishedWithDataProvider:(NSPasteboard *)pasteboard {
    (void)pasteboard;
    [self closeFd];
    if (g_active_lazy_provider == self) {
        g_active_lazy_provider = nil;
    }
}

@end

/// Publishes an image blob path to the general pasteboard lazily via
/// `NSPasteboardItemDataProvider`. Opens a read-only fd BEFORE clearing the pasteboard so
/// missing files never clobber the user's current clipboard, and unlinking history never breaks paste.
int cliply_write_lazy_image_to_pasteboard(
    const char *blob_path,
    const char *self_marker_uti,
    int64_t *out_change_count
) {
    if (!blob_path || blob_path[0] == '\0' || !self_marker_uti || self_marker_uti[0] == '\0') {
        return 0;
    }
    @autoreleasepool {
        NSString *nsPath = [NSString stringWithUTF8String:blob_path];
        NSString *markerType = [NSString stringWithUTF8String:self_marker_uti];
        if (!nsPath || !markerType) {
            return 0;
        }
        int fd = open(blob_path, O_RDONLY | O_CLOEXEC);
        if (fd < 0) {
            return 0;
        }
        struct stat st;
        if (fstat(fd, &st) != 0 || !S_ISREG(st.st_mode) || st.st_size <= 0) {
            close(fd);
            return 0;
        }

        NSPasteboard *pb = [NSPasteboard generalPasteboard];
        [pb clearContents];

        CliplyLazyImageProvider *provider = [[CliplyLazyImageProvider alloc] init];
        provider.blobPath = nsPath;
        provider.blobFd = fd;
        g_active_lazy_provider = provider;

        NSPasteboardItem *item = [[NSPasteboardItem alloc] init];
        [item setData:[@"1" dataUsingEncoding:NSUTF8StringEncoding] forType:markerType];
        [item setDataProvider:provider forTypes:@[NSPasteboardTypePNG, NSPasteboardTypeTIFF]];

        BOOL ok = [pb writeObjects:@[item]];
        if (!ok) {
            [provider closeFd];
            if (g_active_lazy_provider == provider) {
                g_active_lazy_provider = nil;
            }
            return 0;
        }
        if (out_change_count) {
            *out_change_count = (int64_t)pb.changeCount;
        }
        return 1;
    }
}

/// Publishes an animated GIF sticker to the general pasteboard lazily with `public.file-url`
/// (so Chromium/Safari/Electron web editors receive an authentic animated `image/gif` File on Cmd+V)
/// and an fd-backed lazy `com.compuserve.gif` provider (avoiding eager 20 MiB heap reads), plus
/// Cliply's self-marker UTI so our clipboard history poller ignores it.
int cliply_write_gif_to_pasteboard(
    const char *blob_path,
    const char *self_marker_uti,
    int64_t *out_change_count
) {
    if (!blob_path || blob_path[0] == '\0' || !self_marker_uti || self_marker_uti[0] == '\0') {
        return 0;
    }
    @autoreleasepool {
        NSString *nsPath = [NSString stringWithUTF8String:blob_path];
        NSString *markerType = [NSString stringWithUTF8String:self_marker_uti];
        if (!nsPath || !markerType) {
            return 0;
        }
        int fd = open(blob_path, O_RDONLY | O_CLOEXEC);
        if (fd < 0) {
            return 0;
        }
        struct stat st;
        if (fstat(fd, &st) != 0 || !S_ISREG(st.st_mode) || st.st_size <= 0) {
            close(fd);
            return 0;
        }
        NSURL *fileUrl = [NSURL fileURLWithPath:nsPath];
        if (!fileUrl) {
            close(fd);
            return 0;
        }

        NSPasteboard *pb = [NSPasteboard generalPasteboard];
        [pb clearContents];

        CliplyLazyImageProvider *provider = [[CliplyLazyImageProvider alloc] init];
        provider.blobPath = nsPath;
        provider.blobFd = fd;
        g_active_lazy_provider = provider;

        NSPasteboardItem *item = [[NSPasteboardItem alloc] init];
        [item setData:[@"1" dataUsingEncoding:NSUTF8StringEncoding] forType:markerType];
        [item setString:fileUrl.absoluteString forType:NSPasteboardTypeFileURL];
        [item setDataProvider:provider forTypes:@[@"com.compuserve.gif"]];

        BOOL ok = [pb writeObjects:@[item]];
        if (!ok) {
            [provider closeFd];
            if (g_active_lazy_provider == provider) {
                g_active_lazy_provider = nil;
            }
            return 0;
        }
        if (out_change_count) {
            *out_change_count = (int64_t)pb.changeCount;
        }
        return 1;
    }
}

static NSView *cliply_passthrough_hit_test(id self, SEL _cmd, NSPoint point) {
    (void)self;
    (void)_cmd;
    (void)point;
    return nil;
}

static Class cliply_glass_backdrop_class(void) {
    static Class cls = Nil;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        Class base = NSClassFromString(@"NSGlassEffectView");
        if (!base) {
            return;
        }
        Class sub = objc_allocateClassPair(base, "CliplyGlassBackdropView", 0);
        if (!sub) {
            return;
        }
        Method m = class_getInstanceMethod(base, @selector(hitTest:));
        const char *types = m ? method_getTypeEncoding(m) : "@@:{CGPoint=dd}";
        class_addMethod(sub, @selector(hitTest:), (IMP)cliply_passthrough_hit_test, types);
        objc_registerClassPair(sub);
        cls = sub;
    });
    return cls;
}

@interface CliplyVisualEffectBackdropView : NSVisualEffectView
@end

@implementation CliplyVisualEffectBackdropView
- (NSView *)hitTest:(NSPoint)point {
    (void)point;
    return nil;
}
@end

/// Synchronizes macOS NSWindow appearance (`0` = System, `1` = Light Aqua, `2` = Dark Aqua)
/// so native titlebars, `NSGlassEffectView`, and `NSVisualEffectView` match the user's chosen theme.
void cliply_set_window_appearance(void *ns_view_ptr, int theme_mode) {
    if (!ns_view_ptr) {
        return;
    }
    @autoreleasepool {
        NSView *view = (__bridge NSView *)ns_view_ptr;
        NSWindow *window = [view window];
        if (!window) {
            return;
        }
        if (theme_mode == 1) {
            window.appearance = [NSAppearance appearanceNamed:NSAppearanceNameAqua];
        } else if (theme_mode == 2) {
            window.appearance = [NSAppearance appearanceNamed:NSAppearanceNameDarkAqua];
        } else {
            window.appearance = nil;
        }
    }
}

static const void *kCliplyGlassBackdropKey = &kCliplyGlassBackdropKey;

/// Applies native macOS 26 Liquid Glass (`NSGlassEffectView`) behind the softbuffer
/// layer WITHOUT replacing `window.contentView` (`WinitView`), preserving winit's
/// `WindowDelegate::view()` invariant and falling back to `NSVisualEffectView` on macOS 14–15.
/// When `enable_glass == 0`, syncs `opaque`/`backgroundColor`/shadow for solid or translucent
/// Inkstone windows (including restoring native shadow on `transparent(true)` manager windows).
void cliply_apply_window_material(
    void *ns_view_ptr, int enable_glass, double corner_radius, double opacity) {
    if (!ns_view_ptr) {
        return;
    }
    @autoreleasepool {
        NSView *winitView = (__bridge NSView *)ns_view_ptr;
        NSWindow *window = [winitView window];
        if (!window) {
            return;
        }
        CGFloat clamped_alpha = (CGFloat)(opacity < 0.0 ? 0.0 : (opacity > 1.0 ? 1.0 : opacity));
        if (!enable_glass) {
            if (opacity >= 0.999) {
                if (corner_radius <= 0.0) {
                    [window setOpaque:YES];
                    [window setBackgroundColor:[NSColor windowBackgroundColor]];
                    [window setHasShadow:YES];
                    [window invalidateShadow];
                }
                return;
            }
            [window setOpaque:NO];
            [window setBackgroundColor:[NSColor clearColor]];
            if (corner_radius > 0.0) {
                [window setStyleMask:NSWindowStyleMaskBorderless];
                winitView.wantsLayer = YES;
                if (winitView.layer) {
                    winitView.layer.cornerRadius = (CGFloat)corner_radius;
                    winitView.layer.cornerCurve = kCACornerCurveContinuous;
                    winitView.layer.masksToBounds = YES;
                }
            }
            [window setHasShadow:YES];
            [window invalidateShadow];
            return;
        }
        NSView *existing = objc_getAssociatedObject(window, kCliplyGlassBackdropKey);
        if (existing) {
            existing.alphaValue = clamped_alpha;
            Class glassBase = NSClassFromString(@"NSGlassEffectView");
            if (glassBase != Nil && [existing isKindOfClass:glassBase]) {
                SEL selCornerRadius = NSSelectorFromString(@"setCornerRadius:");
                if ([existing respondsToSelector:selCornerRadius]) {
                    ((void (*)(id, SEL, CGFloat))objc_msgSend)(
                        existing, selCornerRadius, (CGFloat)corner_radius);
                }
            }
            if (existing.layer) {
                existing.layer.zPosition = -1000.0;
            }
            return;
        }

        [window setOpaque:NO];
        [window setBackgroundColor:[NSColor clearColor]];
        if (corner_radius > 0.0) {
            // Strip winit's `NSWindowStyleMaskMiniaturizable` so AppKit does not draw a
            // rectangular 1px window border outside our rounded Liquid Glass corners.
            [window setStyleMask:NSWindowStyleMaskBorderless];
        }
        winitView.wantsLayer = YES;
        if (corner_radius > 0.0 && winitView.layer) {
            winitView.layer.cornerRadius = (CGFloat)corner_radius;
            winitView.layer.cornerCurve = kCACornerCurveContinuous;
            winitView.layer.masksToBounds = YES;
        }

        NSView *backdrop = nil;
        BOOL using_liquid_glass = NO;
        Class glassCls = cliply_glass_backdrop_class();
        if (glassCls != Nil) {
            NSView *glass = [[glassCls alloc] initWithFrame:winitView.bounds];
            SEL selStyle = NSSelectorFromString(@"setStyle:");
            if ([glass respondsToSelector:selStyle]) {
                // NSGlassEffectViewStyleRegular == 0
                ((void (*)(id, SEL, NSInteger))objc_msgSend)(glass, selStyle, 0);
            }
            SEL selCornerRadius = NSSelectorFromString(@"setCornerRadius:");
            if ([glass respondsToSelector:selCornerRadius]) {
                ((void (*)(id, SEL, CGFloat))objc_msgSend)(
                    glass, selCornerRadius, (CGFloat)corner_radius);
            }
            glass.autoresizingMask = NSViewWidthSizable | NSViewHeightSizable;
            glass.wantsLayer = YES;
            if (corner_radius > 0.0 && glass.layer) {
                glass.layer.cornerCurve = kCACornerCurveContinuous;
            }
            backdrop = glass;
            using_liquid_glass = YES;
        }
        if (!backdrop) {
            CliplyVisualEffectBackdropView *fx =
                [[CliplyVisualEffectBackdropView alloc] initWithFrame:winitView.bounds];
            fx.material = NSVisualEffectMaterialPopover;
            fx.blendingMode = NSVisualEffectBlendingModeBehindWindow;
            fx.state = NSVisualEffectStateActive;
            fx.wantsLayer = YES;
            if (corner_radius > 0.0 && fx.layer) {
                fx.layer.cornerRadius = (CGFloat)corner_radius;
                fx.layer.cornerCurve = kCACornerCurveContinuous;
                fx.layer.masksToBounds = YES;
            }
            fx.autoresizingMask = NSViewWidthSizable | NSViewHeightSizable;
            backdrop = fx;
        }

        backdrop.alphaValue = clamped_alpha;
        // macOS 26 NSGlassEffectView renders its own native rounded glass edge/elevation;
        // disabling AppKit's rectangular borderless shadow avoids a square outer rim.
        [window setHasShadow:!(using_liquid_glass && corner_radius > 0.0)];

        [winitView addSubview:backdrop positioned:NSWindowBelow relativeTo:nil];
        if (backdrop.layer) {
            backdrop.layer.zPosition = -1000.0;
        }
        [window invalidateShadow];
        __weak NSWindow *weakWin = window;
        dispatch_async(dispatch_get_main_queue(), ^{
            [weakWin invalidateShadow];
        });
        objc_setAssociatedObject(
            window, kCliplyGlassBackdropKey, backdrop, OBJC_ASSOCIATION_ASSIGN);
    }
}

void cliply_set_window_opacity(void *ns_view_ptr, int enable_glass, double opacity) {
    if (!ns_view_ptr) {
        return;
    }
    @autoreleasepool {
        NSView *winitView = (__bridge NSView *)ns_view_ptr;
        NSWindow *window = [winitView window];
        if (!window) {
            return;
        }
        CGFloat clamped = (CGFloat)(opacity < 0.0 ? 0.0 : (opacity > 1.0 ? 1.0 : opacity));
        if (!enable_glass) {
            BOOL is_opaque = opacity >= 0.999;
            if (([window isOpaque] != is_opaque) || ![window hasShadow]) {
                [window setOpaque:is_opaque];
                [window setBackgroundColor:is_opaque ? [NSColor windowBackgroundColor]
                                                     : [NSColor clearColor]];
                [window setHasShadow:YES];
                [window invalidateShadow];
            }
            return;
        }
        NSView *backdrop = objc_getAssociatedObject(window, kCliplyGlassBackdropKey);
        if (backdrop) {
            backdrop.alphaValue = clamped;
        }
    }
}

typedef void (*CliplyEscCallback)(void *ctx);

static id g_sticker_esc_monitor = nil;
static __weak NSWindow *g_sticker_esc_window = nil;
static CliplyEscCallback g_sticker_esc_cb = NULL;
static void *g_sticker_esc_ctx = NULL;

/// Activates the sticker picker window so keyboard events (including Esc) route to it immediately,
/// and installs a local NSEvent monitor that dismisses the window cleanly on Esc (`keyCode == 53`)
/// without an AppKit beep or text-field interception.
void cliply_install_sticker_esc_dismiss(
    void *ns_view_ptr,
    CliplyEscCallback cb,
    void *ctx
) {
    @autoreleasepool {
        if (g_sticker_esc_monitor) {
            [NSEvent removeMonitor:g_sticker_esc_monitor];
            g_sticker_esc_monitor = nil;
        }
        g_sticker_esc_window = nil;
        g_sticker_esc_cb = NULL;
        g_sticker_esc_ctx = NULL;

        if (!ns_view_ptr || !cb) {
            return;
        }
        NSView *view = (__bridge NSView *)ns_view_ptr;
        NSWindow *win = [view window];
        if (!win) {
            return;
        }
        // Ensure Accessory app brings the floating sticker panel to front with keyboard focus.
        #pragma clang diagnostic push
        #pragma clang diagnostic ignored "-Wdeprecated-declarations"
        [[NSApplication sharedApplication] activateIgnoringOtherApps:YES];
        #pragma clang diagnostic pop
        [win makeKeyAndOrderFront:nil];

        g_sticker_esc_window = win;
        g_sticker_esc_cb = cb;
        g_sticker_esc_ctx = ctx;

        g_sticker_esc_monitor = [NSEvent addLocalMonitorForEventsMatchingMask:NSEventMaskKeyDown handler:^NSEvent *(NSEvent *event) {
            NSWindow *target = g_sticker_esc_window;
            if (!target || !target.isVisible || (!target.isKeyWindow && event.window != target)) {
                return event;
            }
            if (event.keyCode == 53) {
                CliplyEscCallback fn_cb = g_sticker_esc_cb;
                void *fn_ctx = g_sticker_esc_ctx;
                if (fn_cb) {
                    fn_cb(fn_ctx);
                }
                return nil;
            }
            return event;
        }];
    }
}

void cliply_uninstall_sticker_esc_dismiss(void) {
    @autoreleasepool {
        if (g_sticker_esc_monitor) {
            [NSEvent removeMonitor:g_sticker_esc_monitor];
            g_sticker_esc_monitor = nil;
        }
        g_sticker_esc_window = nil;
        g_sticker_esc_cb = NULL;
        g_sticker_esc_ctx = NULL;
    }
}

/// Converts a short MP4/MOV/M4V video into a looping animated GIF89a using
/// macOS AVFoundation + ImageIO (zero external binary dependencies).
/// Returns 0 on success, negative error code on failure.
int cliply_convert_video_to_gif(
    const uint8_t *bytes,
    size_t len,
    uint32_t max_dim,
    uint32_t fps,
    double max_duration_sec,
    uint8_t **out_gif,
    size_t *out_len,
    uint32_t *out_w,
    uint32_t *out_h
) {
    if (!bytes || len == 0 || !out_gif || !out_len) {
        return -1;
    }
    *out_gif = NULL;
    *out_len = 0;
    if (out_w) *out_w = 0;
    if (out_h) *out_h = 0;

    if (max_dim < 64) max_dim = 64;
    if (max_dim > 720) max_dim = 720;
    if (fps < 5) fps = 5;
    if (fps > 20) fps = 20;
    if (max_duration_sec < 0.5) max_duration_sec = 0.5;
    if (max_duration_sec > 20.0) max_duration_sec = 20.0;

    @autoreleasepool {
        NSString *tmpName = [NSString stringWithFormat:@"cliply-vid-%@.mp4", [[NSUUID UUID] UUIDString]];
        NSURL *tmpURL = [NSURL fileURLWithPath:[NSTemporaryDirectory() stringByAppendingPathComponent:tmpName]];
        NSData *rawData = [NSData dataWithBytesNoCopy:(void *)bytes length:len freeWhenDone:NO];
        NSError *writeErr = nil;
        if (![rawData writeToURL:tmpURL options:NSDataWritingAtomic error:&writeErr]) {
            return -2;
        }

        int result = -1;
        @try {
            AVURLAsset *asset = [AVURLAsset URLAssetWithURL:tmpURL options:@{
                AVURLAssetPreferPreciseDurationAndTimingKey : @YES,
            }];
            if (!asset) {
                return -3;
            }
            #pragma clang diagnostic push
            #pragma clang diagnostic ignored "-Wdeprecated-declarations"
            NSArray<AVAssetTrack *> *videoTracks = [asset tracksWithMediaType:AVMediaTypeVideo];
            CMTime duration = asset.duration;
            #pragma clang diagnostic pop
            if (videoTracks.count == 0 || !CMTIME_IS_NUMERIC(duration)) {
                return -4;
            }
            double durationSec = CMTimeGetSeconds(duration);
            if (!(durationSec > 0.01) || !isfinite(durationSec)) {
                return -5;
            }
            double effectiveDur = fmin(durationSec, max_duration_sec);

            double targetFps = (double)fps;
            float nominalFps = videoTracks.firstObject.nominalFrameRate;
            if (nominalFps >= 5.0f && nominalFps < (float)targetFps) {
                targetFps = (double)nominalFps;
            }

            NSUInteger frameCount = (NSUInteger)llround(effectiveDur * targetFps);
            if (frameCount < 1) frameCount = 1;
            if (frameCount > 180) frameCount = 180;

            double frameDelay = (frameCount > 1) ? (effectiveDur / (double)frameCount) : 0.1;
            if (frameDelay < 0.04) frameDelay = 0.04;
            if (frameDelay > 1.0) frameDelay = 1.0;

            AVAssetImageGenerator *gen = [AVAssetImageGenerator assetImageGeneratorWithAsset:asset];
            gen.appliesPreferredTrackTransform = YES;
            gen.maximumSize = CGSizeMake((CGFloat)max_dim, (CGFloat)max_dim);
            gen.requestedTimeToleranceBefore = kCMTimeZero;
            gen.requestedTimeToleranceAfter = kCMTimeZero;

            // Stream frames directly into CGImageDestination while holding at most one prior
            // CGImageRef (< 1 MiB) instead of buffering all 180 decoded frames (~158 MiB peak).
            CGImageRef firstImg = NULL;
            NSUInteger firstIdx = 0;
            uint32_t firstW = 0;
            uint32_t firstH = 0;
            for (NSUInteger i = 0; i < frameCount; i++) {
                @autoreleasepool {
                    double sec = (frameCount > 1) ? ((double)i * frameDelay) : 0.0;
                    if (sec >= durationSec) {
                        sec = fmax(0.0, durationSec - 0.01);
                    }
                    CMTime t = CMTimeMakeWithSeconds(sec, 600);
                    #pragma clang diagnostic push
                    #pragma clang diagnostic ignored "-Wdeprecated-declarations"
                    CGImageRef cgImg = [gen copyCGImageAtTime:t actualTime:NULL error:NULL];
                    #pragma clang diagnostic pop
                    if (!cgImg) {
                        gen.requestedTimeToleranceBefore = CMTimeMakeWithSeconds(0.15, 600);
                        gen.requestedTimeToleranceAfter = CMTimeMakeWithSeconds(0.15, 600);
                        #pragma clang diagnostic push
                        #pragma clang diagnostic ignored "-Wdeprecated-declarations"
                        cgImg = [gen copyCGImageAtTime:t actualTime:NULL error:NULL];
                        #pragma clang diagnostic pop
                        gen.requestedTimeToleranceBefore = kCMTimeZero;
                        gen.requestedTimeToleranceAfter = kCMTimeZero;
                    }
                    if (cgImg) {
                        firstW = (uint32_t)CGImageGetWidth(cgImg);
                        firstH = (uint32_t)CGImageGetHeight(cgImg);
                        if (firstW > 0 && firstH > 0) {
                            firstImg = cgImg;
                            firstIdx = i;
                            break;
                        }
                        CGImageRelease(cgImg);
                    }
                }
            }

            if (!firstImg || firstW == 0 || firstH == 0) {
                if (firstImg) CGImageRelease(firstImg);
                return -7;
            }

            NSUInteger remainingCount = frameCount - firstIdx;
            double actualDelay = (remainingCount > 1) ? (effectiveDur / (double)remainingCount) : 0.1;
            if (actualDelay < 0.04) actualDelay = 0.04;
            if (actualDelay > 1.0) actualDelay = 1.0;

            NSMutableData *gifData = [NSMutableData data];
            CFStringRef gifUti = (__bridge CFStringRef)UTTypeGIF.identifier;
            CGImageDestinationRef dest = CGImageDestinationCreateWithData(
                (__bridge CFMutableDataRef)gifData,
                gifUti,
                (size_t)remainingCount,
                NULL
            );
            if (!dest) {
                CGImageRelease(firstImg);
                return -8;
            }

            NSDictionary *fileProps = @{
                (__bridge id)kCGImagePropertyGIFDictionary : @{
                    (__bridge id)kCGImagePropertyGIFLoopCount : @0,
                },
            };
            CGImageDestinationSetProperties(dest, (__bridge CFDictionaryRef)fileProps);

            NSDictionary *frameProps = @{
                (__bridge id)kCGImagePropertyGIFDictionary : @{
                    (__bridge id)kCGImagePropertyGIFDelayTime : @(actualDelay),
                    (__bridge id)kCGImagePropertyGIFUnclampedDelayTime : @(actualDelay),
                },
            };

            CGImageDestinationAddImage(dest, firstImg, (__bridge CFDictionaryRef)frameProps);
            CGImageRef prevImg = firstImg;

            for (NSUInteger i = firstIdx + 1; i < frameCount; i++) {
                @autoreleasepool {
                    double sec = (frameCount > 1) ? ((double)i * frameDelay) : 0.0;
                    if (sec >= durationSec) {
                        sec = fmax(0.0, durationSec - 0.01);
                    }
                    CMTime t = CMTimeMakeWithSeconds(sec, 600);
                    #pragma clang diagnostic push
                    #pragma clang diagnostic ignored "-Wdeprecated-declarations"
                    CGImageRef cgImg = [gen copyCGImageAtTime:t actualTime:NULL error:NULL];
                    #pragma clang diagnostic pop
                    if (!cgImg) {
                        gen.requestedTimeToleranceBefore = CMTimeMakeWithSeconds(0.15, 600);
                        gen.requestedTimeToleranceAfter = CMTimeMakeWithSeconds(0.15, 600);
                        #pragma clang diagnostic push
                        #pragma clang diagnostic ignored "-Wdeprecated-declarations"
                        cgImg = [gen copyCGImageAtTime:t actualTime:NULL error:NULL];
                        #pragma clang diagnostic pop
                        gen.requestedTimeToleranceBefore = kCMTimeZero;
                        gen.requestedTimeToleranceAfter = kCMTimeZero;
                    }
                    if (cgImg) {
                        CGImageDestinationAddImage(dest, cgImg, (__bridge CFDictionaryRef)frameProps);
                        CGImageRelease(prevImg);
                        prevImg = cgImg;
                    } else {
                        // Keep exact frame slot count and steady cadence if a single keyframe seek fails.
                        CGImageDestinationAddImage(dest, prevImg, (__bridge CFDictionaryRef)frameProps);
                    }
                }
            }

            CGImageRelease(prevImg);
            BOOL finalized = CGImageDestinationFinalize(dest);
            CFRelease(dest);

            if (!finalized || gifData.length < 6) {
                return -9;
            }

            uint8_t *buf = (uint8_t *)malloc(gifData.length);
            if (!buf) {
                return -10;
            }
            memcpy(buf, gifData.bytes, gifData.length);
            // ImageIO sometimes emits a GIF87a header even with GCE/NETSCAPE2.0 animation blocks;
            // normalize animated outputs to standard GIF89a for maximum web/IM compatibility.
            if (remainingCount > 1 && gifData.length >= 6 && memcmp(buf, "GIF87a", 6) == 0) {
                memcpy(buf, "GIF89a", 6);
            }
            *out_gif = buf;
            *out_len = gifData.length;
            if (out_w) *out_w = firstW;
            if (out_h) *out_h = firstH;
            result = 0;
        } @finally {
            [[NSFileManager defaultManager] removeItemAtURL:tmpURL error:nil];
        }
        return result;
    }
}
