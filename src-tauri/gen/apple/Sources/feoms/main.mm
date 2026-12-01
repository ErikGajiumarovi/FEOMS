#import <AVFAudio/AVFAudio.h>

#include "bindings/bindings.h"

int main(int argc, char * argv[]) {
    @autoreleasepool {
        NSError *error = nil;
        // Set the playback category without interrupting existing audio at launch.
        if (![[AVAudioSession sharedInstance] setCategory:AVAudioSessionCategoryPlayback error:&error]) {
            NSLog(@"Could not configure FEOMS playback: %@", error);
        }
        ffi::start_app();
        return 0;
    }
}
