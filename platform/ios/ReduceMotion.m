// Reduce Motion for the app's own animations (src/motion.rs).

#import <UIKit/UIKit.h>

extern void hidemail_reduce_motion_changed(void);

bool hidemail_reduce_motion(void) {
    return UIAccessibilityIsReduceMotionEnabled();
}

void hidemail_watch_reduce_motion(void) {
    [NSNotificationCenter.defaultCenter
        addObserverForName:UIAccessibilityReduceMotionStatusDidChangeNotification
                    object:nil
                     queue:NSOperationQueue.mainQueue
                usingBlock:^(NSNotification *notification) {
                    (void)notification;
                    hidemail_reduce_motion_changed();
                }];
}
