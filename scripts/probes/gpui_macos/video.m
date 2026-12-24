// Isolated, one-window fixture using the same libmpv/CAOpenGLLayer path as Iris.
// The host polls frame readiness here instead of running Iris's render worker.
#define GL_SILENCE_DEPRECATION
#import <AppKit/AppKit.h>
#import <QuartzCore/QuartzCore.h>
#import <OpenGL/gl3.h>
#include <mpv/client.h>
#include <mpv/render_gl.h>
#include <dlfcn.h>
#include <stdatomic.h>

static mpv_handle *player;
static mpv_render_context *renderer;
static CGLPixelFormatObj format;
static CGLContextObj gl;
static atomic_bool pending;
static atomic_int draws, failures;
static int loads;
static __weak NSView *movie;
static int clicks;
int native_clicks(void) {return clicks;}
@interface TestVideoView : NSView
@end
@implementation TestVideoView
- (void)mouseDown:(NSEvent *)event { clicks++; }
@end

static void *resolve(void *ctx,const char *name) {return dlsym(RTLD_DEFAULT, name);}
static void notify(void *ctx) {pending = true;}

#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
@interface VideoProbeLayer : CAOpenGLLayer
@end
@implementation VideoProbeLayer
- (CGLPixelFormatObj)copyCGLPixelFormatForDisplayMask:(uint32_t)mask {
    return CGLRetainPixelFormat(format);
}
- (CGLContextObj)copyCGLContextForPixelFormat:(CGLPixelFormatObj)fmt {
    return CGLRetainContext(gl);
}
- (void)drawInCGLContext:(CGLContextObj)ctx pixelFormat:(CGLPixelFormatObj)fmt
            forLayerTime:(CFTimeInterval)t displayTime:(const CVTimeStamp *)ts {
    if (!renderer) return;
    GLint fb, vp[4];
    glGetIntegerv(GL_FRAMEBUFFER_BINDING,&fb);
    glGetIntegerv(GL_VIEWPORT,vp);
    if (!vp[2] || !vp[3]) return;
    mpv_opengl_fbo fbo={.fbo=fb,.w=vp[2],.h=vp[3]};
    int flip=1, block=0;
    mpv_render_param params[]={
        {MPV_RENDER_PARAM_OPENGL_FBO,&fbo},{MPV_RENDER_PARAM_FLIP_Y,&flip},
        {MPV_RENDER_PARAM_BLOCK_FOR_TARGET_TIME,&block},{0}
    };
    if (mpv_render_context_render(renderer,params)<0) {failures++;return;}
    draws++;
    [super drawInCGLContext:ctx pixelFormat:fmt forLayerTime:t displayTime:ts];
    mpv_render_context_report_swap(renderer);
}
@end

static void check(int code) {
    if (code < 0) {fprintf(stderr,"mpv: %s\n",mpv_error_string(code));exit(2);}
}
void *make_view(double scale) {
    CGLPixelFormatAttribute attrs[]={ kCGLPFAOpenGLProfile,(CGLPixelFormatAttribute)kCGLOGLPVersion_3_2_Core,
        kCGLPFADoubleBuffer,kCGLPFAAccelerated,kCGLPFAAllowOfflineRenderers,
        kCGLPFASupportsAutomaticGraphicsSwitching,kCGLPFAColorSize,24,kCGLPFAAlphaSize,8,0};
    GLint n=0;
    if(CGLChoosePixelFormat(attrs,&format,&n) || CGLCreateContext(format,NULL,&gl)) exit(3);
    player=mpv_create();
    if(!player) exit(4);
    check(mpv_set_option_string(player,"config","no"));
    check(mpv_set_option_string(player,"load-scripts","no"));
    check(mpv_set_option_string(player,"vo","libmpv"));
    check(mpv_set_option_string(player,"audio","no"));
    check(mpv_set_option_string(player,"hwdec","no"));
    check(mpv_initialize(player));
    CGLContextObj prior=CGLGetCurrentContext();
    CGLSetCurrentContext(gl);
    mpv_opengl_init_params init={.get_proc_address=resolve};
    mpv_render_param params[]={{MPV_RENDER_PARAM_API_TYPE,MPV_RENDER_API_TYPE_OPENGL},
                              {MPV_RENDER_PARAM_OPENGL_INIT_PARAMS,&init},{0}};
    check(mpv_render_context_create(&renderer,player,params));
    mpv_render_context_set_update_callback(renderer,notify,NULL);
    CGLSetCurrentContext(prior);
    VideoProbeLayer *layer=[VideoProbeLayer new];
    layer.asynchronous=NO;
    layer.opaque=YES;
    layer.needsDisplayOnBoundsChange=YES;
    layer.contentsScale=scale;
    NSView *view=[[TestVideoView alloc] initWithFrame:NSMakeRect(0,0,320,180)];
    view.layer=layer;
    view.wantsLayer=YES;
    movie=view;
    NSString *path=[NSFileManager.defaultManager.currentDirectoryPath stringByAppendingPathComponent:@"fixture.mp4"];
    const char *cmd[]={"loadfile",path.fileSystemRepresentation,NULL};
    check(mpv_command(player,cmd));
    return (__bridge_retained void *)view;
}
void release_view(void *view) {
    CFRelease(view);
}
void pump_video(void) {
    for (;;) {
        mpv_event *event=mpv_wait_event(player,0);
        if (event->event_id==MPV_EVENT_NONE) break;
        if (event->event_id==MPV_EVENT_FILE_LOADED) loads++;
        if (event->event_id==MPV_EVENT_END_FILE) {
            mpv_event_end_file *end=event->data;
            if (end->reason==MPV_END_FILE_REASON_ERROR) check(end->error);
        }
    }
    if (movie && !movie.hiddenOrHasHiddenAncestor && atomic_exchange(&pending,false)) {
        CGLContextObj prior=CGLGetCurrentContext();
        CGLSetCurrentContext(gl);
        mpv_render_context_update(renderer);
        CGLSetCurrentContext(prior);
        [movie.layer display];
    }
}
int video_loaded(void) { return loads==1 && draws>0; }
int inspect_video(void) {
    NSView *view=movie;
    NSRect r=[view convertRect:view.bounds toView:view.window.contentView];
    NSRect clip=view.visibleRect;
    double pos=0;
    mpv_get_property(player,"time-pos",MPV_FORMAT_DOUBLE,&pos);
    fprintf(stderr,"VIDEO attached=%d hidden=%d frame=%.0f,%.0f,%.0f,%.0f visible=%.0fx%.0f loads=%d t=%.2f draws=%d errors=%d\n",
        view.superview!=nil,view.hiddenOrHasHiddenAncestor,r.origin.x,r.origin.y,r.size.width,r.size.height,
        clip.size.width,clip.size.height,loads,pos,draws,failures);
    return (loads!=1 || failures!=0 || !draws) ? -1 : view.superview!=nil;
}
void stop_video(void) {
    mpv_render_context_set_update_callback(renderer,NULL,NULL);
    CGLContextObj prior=CGLGetCurrentContext();
    CGLSetCurrentContext(gl);
    mpv_render_context_free(renderer);
    renderer=NULL;
    CGLSetCurrentContext(prior);
    mpv_terminate_destroy(player);
    CGLReleaseContext(gl);
    CGLReleasePixelFormat(format);
}
#pragma clang diagnostic pop
