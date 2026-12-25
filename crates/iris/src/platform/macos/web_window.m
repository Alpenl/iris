// A user-opened browser window. No page content, cookies, or script bridge are
// exposed to the plugin. Keep the origin visible outside the document.
#import <WebKit/WebKit.h>

@interface IrisWebWindow : NSWindowController <NSWindowDelegate, WKNavigationDelegate>
@property(nonatomic, strong) WKWebView *page;
@property(nonatomic, copy) NSURL *start;
@property(nonatomic, strong) NSTextField *status;
@end

static NSMutableSet<IrisWebWindow *> *windows;

@implementation IrisWebWindow
- (BOOL)allows:(NSURL *)url {
    return [url.scheme.lowercaseString isEqualToString:@"https"] &&
        [url.host.lowercaseString isEqualToString:self.start.host.lowercaseString] &&
        (!url.port || url.port.integerValue == 443) && !url.user && !url.password;
}
- (void)webView:(WKWebView *)view decidePolicyForNavigationAction:(WKNavigationAction *)action
        decisionHandler:(void (^)(WKNavigationActionPolicy))decide {
    if (action.targetFrame && (!action.targetFrame.mainFrame || [self allows:action.request.URL])) {
        decide(WKNavigationActionPolicyAllow);
    } else {
        self.status.stringValue = @"已阻止跨站跳转或新窗口";
        decide(WKNavigationActionPolicyCancel);
    }
}
- (void)webView:(WKWebView *)view decidePolicyForNavigationResponse:(WKNavigationResponse *)response
        decisionHandler:(void (^)(WKNavigationResponsePolicy))decide {
    decide(response.canShowMIMEType && (!response.forMainFrame || [self allows:response.response.URL])
        ? WKNavigationResponsePolicyAllow : WKNavigationResponsePolicyCancel);
}
- (void)webView:(WKWebView *)view didStartProvisionalNavigation:(WKNavigation *)navigation {
    self.status.stringValue = @"正在加载…";
}
- (void)webView:(WKWebView *)view didFinishNavigation:(WKNavigation *)navigation {
    self.status.stringValue = @"";
}
- (void)webView:(WKWebView *)view didFailNavigation:(WKNavigation *)nav withError:(NSError *)error {
    if (error.code != NSURLErrorCancelled) self.status.stringValue = @"加载失败，请重试";
}
- (void)webView:(WKWebView *)view didFailProvisionalNavigation:(WKNavigation *)nav withError:(NSError *)error {
    [self webView:view didFailNavigation:nav withError:error];
}
- (void)webViewWebContentProcessDidTerminate:(WKWebView *)view {
    self.status.stringValue = @"页面已停止，请刷新";
}
- (void)goHome:(id)sender { [self.page loadRequest:[NSURLRequest requestWithURL:self.start]]; }
- (void)back:(id)sender { [self.page goBack]; }
- (void)refresh:(id)sender { [self.page reload]; }
- (void)windowWillClose:(NSNotification *)note {
    self.page.navigationDelegate = nil;
    [self.page stopLoading];
    self.window.contentView = nil;
    self.page = nil;
    dispatch_async(dispatch_get_main_queue(), ^{ [windows removeObject:self]; });
}
- (void)open:(NSURL *)url {
    self.start = url;
    NSWindow *window = [[NSWindow alloc] initWithContentRect:NSMakeRect(0,0,990,760)
        styleMask:NSWindowStyleMaskTitled|NSWindowStyleMaskClosable|NSWindowStyleMaskResizable|NSWindowStyleMaskMiniaturizable
        backing:NSBackingStoreBuffered defer:NO];
    self.window = window;
    window.releasedWhenClosed = NO;
    window.delegate = self;
    window.title = [@"Iris   ·   https://" stringByAppendingString:url.host];
    window.contentMinSize = NSMakeSize(410,360);
    [window center];
    WKWebViewConfiguration *config = [WKWebViewConfiguration new];
    // WebKit's own persistent store keeps signed-in sessions between visits.
    config.websiteDataStore = WKWebsiteDataStore.defaultDataStore;
    config.mediaTypesRequiringUserActionForPlayback = WKAudiovisualMediaTypeAudio;
    if (@available(macOS 12.3, *)) config.preferences.elementFullscreenEnabled = YES;
    self.page = [[WKWebView alloc] initWithFrame:NSZeroRect configuration:config];
    self.page.navigationDelegate = self;
    self.page.allowsBackForwardNavigationGestures = YES;
    self.status = [NSTextField labelWithString:@""];
    NSStackView *bar = [NSStackView stackViewWithViews:@[
        [NSButton buttonWithTitle:@"返回" target:self action:@selector(back:)],
        [NSButton buttonWithTitle:@"主页" target:self action:@selector(goHome:)],
        [NSButton buttonWithTitle:@"刷新" target:self action:@selector(refresh:)], self.status]];
    NSView *root = window.contentView;
    for (NSView *view in @[bar,self.page]) {
        view.translatesAutoresizingMaskIntoConstraints = NO;
        [root addSubview:view];
    }
    [NSLayoutConstraint activateConstraints:@[
        [bar.leadingAnchor constraintEqualToAnchor:root.leadingAnchor constant:10],
        [bar.topAnchor constraintEqualToAnchor:root.topAnchor constant:6],
        [self.page.topAnchor constraintEqualToAnchor:bar.bottomAnchor constant:6],
        [self.page.leadingAnchor constraintEqualToAnchor:root.leadingAnchor],
        [self.page.trailingAnchor constraintEqualToAnchor:root.trailingAnchor],
        [self.page.bottomAnchor constraintEqualToAnchor:root.bottomAnchor]]];
    [window makeKeyAndOrderFront:nil];
    [self goHome:nil];
}
@end

void iris_web_open(const char *address) {
    NSURL *url = [NSURL URLWithString:[NSString stringWithUTF8String:address]];
    if (!url.host.length) return;
    // AppKit can synchronously report focus changes to GPUI. Wait for the
    // current GPUI event and its mutable window borrow to finish first.
    dispatch_async(dispatch_get_main_queue(), ^{
        if (!windows) windows = [NSMutableSet set];
        for (IrisWebWindow *existing in windows) {
            if ([existing.start isEqual:url]) {
                [existing.window makeKeyAndOrderFront:nil];
                return;
            }
        }
        IrisWebWindow *controller = [IrisWebWindow new];
        controller.start = url;
        if (![controller allows:url]) return;
        [windows addObject:controller];
        [controller open:url];
    });
}
