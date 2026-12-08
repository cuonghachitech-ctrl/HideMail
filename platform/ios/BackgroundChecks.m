#import <BackgroundTasks/BackgroundTasks.h>
#import <UIKit/UIKit.h>
#include <os/lock.h>
#include <stdbool.h>

// Checking for new mail while HideMail is in the background. Without a
// push server, iOS wakes the app now and then with a background app refresh
// task, at times it picks from how the app is used, and gives it about half a
// minute. src/platform/ios.rs owns the Rust side.

// Info.plist permits this identifier (BGTaskSchedulerPermittedIdentifiers).
static NSString *const HideMailCheckIdentifier = @"com.hachitech.hidemail.check";

// The earliest a check may start after the user left the app or the last
// check ended. iOS decides when it really runs.
static const NSTimeInterval HideMailCheckInterval = 15 * 60;

void *hidemail_stay_awake_begin(void);
void hidemail_stay_awake_end(void *awake);

extern void *hidemail_check_for_mail(void *context);
extern void hidemail_cancel_check(void *check);
extern void hidemail_release_check(void *check);
extern bool hidemail_wants_background_checks(void);
extern void hidemail_app_became_active(void);
extern void hidemail_background_refresh_changed(void);

// Asks iOS for the next check, or cancels it when the user wants nothing a
// check brings. It may block, so it runs off the main thread.
static void hidemail_schedule_check(void) {
    BGTaskScheduler *scheduler = BGTaskScheduler.sharedScheduler;
    if (!hidemail_wants_background_checks()) {
        [scheduler cancelTaskRequestWithIdentifier:HideMailCheckIdentifier];
        return;
    }
    BGAppRefreshTaskRequest *request =
        [[BGAppRefreshTaskRequest alloc] initWithIdentifier:HideMailCheckIdentifier];
    request.earliestBeginDate = [NSDate dateWithTimeIntervalSinceNow:HideMailCheckInterval];
    NSError *error = nil;
    // Fails while Background App Refresh is off, which Settings explains.
    if (![scheduler submitTaskRequest:request error:&error]) {
        NSLog(@"could not schedule a check for new mail: %@", error);
    }
}

// Keeps the app running in the background, up to the half minute or so iOS
// allows, until it is ended or iOS wants the time back.
@interface HideMailAwake : NSObject
- (void)end;
@end

@implementation HideMailAwake {
    os_unfair_lock _lock;
    UIBackgroundTaskIdentifier _task;
}

- (instancetype)init {
    if ((self = [super init])) {
        _lock = OS_UNFAIR_LOCK_INIT;
        __weak HideMailAwake *weakSelf = self;
        // UIKit allows this from any thread.
        _task = [UIApplication.sharedApplication
            beginBackgroundTaskWithName:@"HideMail"
                      expirationHandler:^{
                          [weakSelf end];
                      }];
    }
    return self;
}

- (void)end {
    os_unfair_lock_lock(&_lock);
    UIBackgroundTaskIdentifier task = _task;
    _task = UIBackgroundTaskInvalid;
    os_unfair_lock_unlock(&_lock);
    if (task != UIBackgroundTaskInvalid) {
        [UIApplication.sharedApplication endBackgroundTask:task];
    }
}

- (void)dealloc {
    [self end];
}
@end

void *hidemail_stay_awake_begin(void) {
    return (__bridge_retained void *)[[HideMailAwake alloc] init];
}

void hidemail_stay_awake_end(void *awake) {
    HideMailAwake *held = (__bridge_transfer HideMailAwake *)awake;
    [held end];
}

// One check iOS started. It is completed once: when the app has told of the
// new mail, or when iOS wants its time back, whichever comes first.
@interface HideMailCheck : NSObject
- (instancetype)initWithTask:(BGTask *)task;
- (void)start;
- (void)finish:(BOOL)success;
- (void)expire;
@end

@implementation HideMailCheck {
    BGTask *_task;
    os_unfair_lock _lock;
    // The Rust side's handle, released with this object.
    void *_check;
    BOOL _finished;
}

- (instancetype)initWithTask:(BGTask *)task {
    if ((self = [super init])) {
        _task = task;
        _lock = OS_UNFAIR_LOCK_INIT;
    }
    return self;
}

- (void)start {
    // The Rust side keeps a reference until it reports back through
    // hidemail_check_finished.
    void *check = hidemail_check_for_mail((__bridge_retained void *)self);
    os_unfair_lock_lock(&_lock);
    _check = check;
    os_unfair_lock_unlock(&_lock);
}

- (void)finish:(BOOL)success {
    os_unfair_lock_lock(&_lock);
    BOOL first = !_finished;
    _finished = YES;
    os_unfair_lock_unlock(&_lock);
    if (first) {
        // The next check, now that this one has settled what the app wants.
        hidemail_schedule_check();
        [_task setTaskCompletedWithSuccess:success];
    }
}

- (void)expire {
    os_unfair_lock_lock(&_lock);
    void *check = _check;
    os_unfair_lock_unlock(&_lock);
    if (check) {
        hidemail_cancel_check(check);
    }
    [self finish:NO];
}

- (void)dealloc {
    if (_check) {
        hidemail_release_check(_check);
    }
}
@end

// The Rust side is done with a check; `context` is the reference it kept.
void hidemail_check_finished(void *context, bool checked) {
    HideMailCheck *check = (__bridge_transfer HideMailCheck *)context;
    [check finish:checked];
}

// Called on the main thread before the app finishes launching, as iOS
// requires of a background task's launch handler.
void hidemail_register_background_checks(void) {
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        [BGTaskScheduler.sharedScheduler
            registerForTaskWithIdentifier:HideMailCheckIdentifier
                               usingQueue:nil
                            launchHandler:^(BGTask *task) {
                                HideMailCheck *check = [[HideMailCheck alloc] initWithTask:task];
                                task.expirationHandler = ^{
                                    [check expire];
                                };
                                [check start];
                            }];
        NSNotificationCenter *center = NSNotificationCenter.defaultCenter;
        NSOperationQueue *main = NSOperationQueue.mainQueue;
        [center addObserverForName:UIApplicationDidEnterBackgroundNotification
                            object:nil
                             queue:main
                        usingBlock:^(NSNotification *notification) {
                            (void)notification;
                            void *awake = hidemail_stay_awake_begin();
                            dispatch_async(dispatch_get_global_queue(QOS_CLASS_UTILITY, 0), ^{
                                hidemail_schedule_check();
                                hidemail_stay_awake_end(awake);
                            });
                        }];
        [center addObserverForName:UIApplicationDidBecomeActiveNotification
                            object:nil
                             queue:main
                        usingBlock:^(NSNotification *notification) {
                            (void)notification;
                            hidemail_app_became_active();
                        }];
        for (NSNotificationName name in @[
                 UIApplicationBackgroundRefreshStatusDidChangeNotification,
                 NSProcessInfoPowerStateDidChangeNotification,
             ]) {
            [center addObserverForName:name
                                object:nil
                                 queue:main
                            usingBlock:^(NSNotification *notification) {
                                (void)notification;
                                hidemail_background_refresh_changed();
                            }];
        }
    });
}

// Whether the app is in front of the user. Main thread only.
bool hidemail_app_is_active(void) {
    return UIApplication.sharedApplication.applicationState == UIApplicationStateActive;
}

// 0 when iOS checks for mail in the background, 1 when Background App Refresh
// is off for the app or restricted, 2 in Low Power Mode, which turns it off
// for every app. Main thread only.
int hidemail_background_refresh_state(void) {
    if (NSProcessInfo.processInfo.isLowPowerModeEnabled) {
        return 2;
    }
    return UIApplication.sharedApplication.backgroundRefreshStatus ==
                   UIBackgroundRefreshStatusAvailable
               ? 0
               : 1;
}

static void hidemail_open(NSString *link) {
    dispatch_async(dispatch_get_main_queue(), ^{
        NSURL *url = [NSURL URLWithString:link];
        if (url) {
            [UIApplication.sharedApplication openURL:url options:@{} completionHandler:nil];
        }
    });
}

// The app's notification settings.
void hidemail_open_notification_settings(void) {
    hidemail_open(UIApplicationOpenNotificationSettingsURLString);
}

// The app's page in Settings, where Background App Refresh is turned on.
void hidemail_open_app_settings(void) {
    hidemail_open(UIApplicationOpenSettingsURLString);
}
