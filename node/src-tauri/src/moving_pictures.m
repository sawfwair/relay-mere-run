// The parts of macOS that joining takes needs: reading and writing the frames of
// a video, cutting a piece out of a picture, and finding people and their mouths
// in a frame. Frames are 8-bit BGRA, rows top down with nothing between them.
// Everything that is decided about them is decided in Rust.

#import <AVFoundation/AVFoundation.h>
#import <CoreImage/CoreImage.h>
#import <Foundation/Foundation.h>
#import <ImageIO/ImageIO.h>
#import <Vision/Vision.h>

static const size_t kBytes = 4;

static void say(char *why, size_t room, NSString *text) {
    if (why && room) strlcpy(why, text.UTF8String ?: "unknown", room);
}

static NSURL *fileURL(const char *path) {
    return [NSURL fileURLWithPath:[NSString stringWithUTF8String:path]];
}

// ---- Reading a video ----

@interface MereFrames : NSObject
@property(nonatomic) AVAssetReader *reader;
@property(nonatomic) AVAssetReaderTrackOutput *output;
@property(nonatomic) size_t width, height;
@end
@implementation MereFrames
@end

void *mere_frames_open(const char *path, size_t *width, size_t *height, double *fps, char *why, size_t room) {
    @autoreleasepool {
        AVURLAsset *asset = [AVURLAsset URLAssetWithURL:fileURL(path) options:nil];
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
        AVAssetTrack *track = [asset tracksWithMediaType:AVMediaTypeVideo].firstObject;
#pragma clang diagnostic pop
        if (!track) { say(why, room, @"it has no picture track"); return NULL; }
        NSError *error = nil;
        AVAssetReader *reader = [AVAssetReader assetReaderWithAsset:asset error:&error];
        if (!reader) { say(why, room, error.localizedDescription); return NULL; }
        AVAssetReaderTrackOutput *output = [AVAssetReaderTrackOutput assetReaderTrackOutputWithTrack:track
            outputSettings:@{(id)kCVPixelBufferPixelFormatTypeKey : @(kCVPixelFormatType_32BGRA)}];
        output.alwaysCopiesSampleData = NO;
        if (![reader canAddOutput:output]) { say(why, room, @"its frames cannot be read"); return NULL; }
        [reader addOutput:output];
        if (![reader startReading]) { say(why, room, reader.error.localizedDescription); return NULL; }
        MereFrames *frames = [MereFrames new];
        frames.reader = reader;
        frames.output = output;
        frames.width = (size_t)track.naturalSize.width;
        frames.height = (size_t)track.naturalSize.height;
        *width = frames.width;
        *height = frames.height;
        *fps = track.nominalFrameRate;
        return (void *)CFBridgingRetain(frames);
    }
}

/// 1 with a frame, 0 at the end, -1 when it broke off.
int mere_frames_next(void *handle, uint8_t *into, char *why, size_t room) {
    @autoreleasepool {
        MereFrames *frames = (__bridge MereFrames *)handle;
        CMSampleBufferRef sample = [frames.output copyNextSampleBuffer];
        if (!sample) {
            if (frames.reader.status == AVAssetReaderStatusCompleted) return 0;
            say(why, room, frames.reader.error.localizedDescription);
            return -1;
        }
        CVImageBufferRef image = CMSampleBufferGetImageBuffer(sample);
        BOOL fits = image && CVPixelBufferGetWidth(image) == frames.width && CVPixelBufferGetHeight(image) == frames.height;
        if (fits) {
            CVPixelBufferLockBaseAddress(image, kCVPixelBufferLock_ReadOnly);
            const uint8_t *from = CVPixelBufferGetBaseAddress(image);
            size_t stride = CVPixelBufferGetBytesPerRow(image), row = frames.width * kBytes;
            for (size_t y = 0; y < frames.height; y++) memcpy(into + y * row, from + y * stride, row);
            CVPixelBufferUnlockBaseAddress(image, kCVPixelBufferLock_ReadOnly);
        } else {
            say(why, room, @"a frame has another size");
        }
        CFRelease(sample);
        return fits ? 1 : -1;
    }
}

void mere_frames_close(void *handle) {
    MereFrames *frames = CFBridgingRelease(handle);
    [frames.reader cancelReading];
}

// ---- Writing a video ----

@interface MereFilm : NSObject
@property(nonatomic) AVAssetWriter *writer;
@property(nonatomic) AVAssetWriterInput *picture, *sound;
@property(nonatomic) AVAssetWriterInputPixelBufferAdaptor *adaptor;
/// Where frames come from. The adaptor has a pool too, but the writer swaps that
/// one for another during the first frames and frees it, even while it is in use.
@property(nonatomic) CVPixelBufferPoolRef frames;
@property(nonatomic) AVAssetReader *soundReader;
@property(nonatomic) AVAssetReaderTrackOutput *soundOutput;
@property(nonatomic) size_t width, height;
@property(nonatomic) int fps;
@property(nonatomic) int64_t count;
@end
@implementation MereFilm
- (void)dealloc {
    CVPixelBufferPoolRelease(_frames);
}
@end

/// `sound` is a WAV that plays under the whole of it, or NULL.
void *mere_film_open(const char *path, size_t width, size_t height, int fps, const char *sound, char *why, size_t room) {
    @autoreleasepool {
        NSError *error = nil;
        AVAssetWriter *writer = [AVAssetWriter assetWriterWithURL:fileURL(path) fileType:AVFileTypeMPEG4 error:&error];
        if (!writer) { say(why, room, error.localizedDescription); return NULL; }
        MereFilm *film = [MereFilm new];
        film.writer = writer;
        film.width = width;
        film.height = height;
        film.fps = fps;
        film.picture = [AVAssetWriterInput assetWriterInputWithMediaType:AVMediaTypeVideo outputSettings:@{
            AVVideoCodecKey : AVVideoCodecTypeH264,
            AVVideoWidthKey : @(width),
            AVVideoHeightKey : @(height),
            AVVideoColorPropertiesKey : @{
                AVVideoColorPrimariesKey : AVVideoColorPrimaries_ITU_R_709_2,
                AVVideoTransferFunctionKey : AVVideoTransferFunction_ITU_R_709_2,
                AVVideoYCbCrMatrixKey : AVVideoYCbCrMatrix_ITU_R_709_2
            },
            AVVideoCompressionPropertiesKey : @{
                AVVideoAverageBitRateKey : @(MAX(6000000, (long)(width * height * (size_t)fps) / 2)),
                AVVideoProfileLevelKey : AVVideoProfileLevelH264HighAutoLevel
            }
        }];
        film.picture.expectsMediaDataInRealTime = NO;
        film.adaptor = [AVAssetWriterInputPixelBufferAdaptor assetWriterInputPixelBufferAdaptorWithAssetWriterInput:film.picture
            sourcePixelBufferAttributes:nil];
        CVPixelBufferPoolRef frames = NULL;
        CVPixelBufferPoolCreate(NULL, NULL, (__bridge CFDictionaryRef)@{
            (id)kCVPixelBufferPixelFormatTypeKey : @(kCVPixelFormatType_32BGRA),
            (id)kCVPixelBufferWidthKey : @(width),
            (id)kCVPixelBufferHeightKey : @(height),
            (id)kCVPixelBufferIOSurfacePropertiesKey : @{}
        }, &frames);
        film.frames = frames;
        if (!frames) { say(why, room, @"there is no room for its frames"); return NULL; }
        [writer addInput:film.picture];
        if (sound) {
            AVURLAsset *asset = [AVURLAsset URLAssetWithURL:fileURL(sound) options:nil];
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
            AVAssetTrack *track = [asset tracksWithMediaType:AVMediaTypeAudio].firstObject;
#pragma clang diagnostic pop
            film.soundReader = track ? [AVAssetReader assetReaderWithAsset:asset error:&error] : nil;
            if (!film.soundReader) { say(why, room, error.localizedDescription ?: @"the sound cannot be read"); return NULL; }
            film.soundOutput = [AVAssetReaderTrackOutput assetReaderTrackOutputWithTrack:track outputSettings:@{
                AVFormatIDKey : @(kAudioFormatLinearPCM), AVLinearPCMBitDepthKey : @16, AVLinearPCMIsFloatKey : @NO,
                AVLinearPCMIsBigEndianKey : @NO, AVLinearPCMIsNonInterleaved : @NO, AVSampleRateKey : @48000, AVNumberOfChannelsKey : @2
            }];
            [film.soundReader addOutput:film.soundOutput];
            film.sound = [AVAssetWriterInput assetWriterInputWithMediaType:AVMediaTypeAudio outputSettings:@{
                AVFormatIDKey : @(kAudioFormatMPEG4AAC), AVSampleRateKey : @48000, AVNumberOfChannelsKey : @2, AVEncoderBitRateKey : @192000
            }];
            film.sound.expectsMediaDataInRealTime = NO;
            [writer addInput:film.sound];
        }
        if (![writer startWriting]) { say(why, room, writer.error.localizedDescription); return NULL; }
        [writer startSessionAtSourceTime:kCMTimeZero];
        return (void *)CFBridgingRetain(film);
    }
}

/// Sound goes in as far as the pictures are, or the writer would wait for it.
static BOOL addSound(MereFilm *film, double until, BOOL last) {
    if (!film.sound || !film.soundOutput) return YES;
    if (film.soundReader.status == AVAssetReaderStatusUnknown && ![film.soundReader startReading]) return NO;
    while (last || film.sound.isReadyForMoreMediaData) {
        if (last) while (!film.sound.isReadyForMoreMediaData && film.writer.status == AVAssetWriterStatusWriting) usleep(1000);
        if (!film.sound.isReadyForMoreMediaData) return NO;
        CMSampleBufferRef piece = [film.soundOutput copyNextSampleBuffer];
        double at = piece ? CMTimeGetSeconds(CMSampleBufferGetPresentationTimeStamp(piece)) : 0;
        if (!piece || at >= until) {
            if (piece) CFRelease(piece);
            film.soundOutput = nil;
            [film.sound markAsFinished];
            return film.soundReader.status != AVAssetReaderStatusFailed;
        }
        BOOL added = [film.sound appendSampleBuffer:piece];
        CFRelease(piece);
        if (!added) return NO;
    }
    return YES;
}

int mere_film_add(void *handle, const uint8_t *frame, double length, char *why, size_t room) {
    @autoreleasepool {
        MereFilm *film = (__bridge MereFilm *)handle;
        while (!film.picture.isReadyForMoreMediaData && film.writer.status == AVAssetWriterStatusWriting) {
            if (!addSound(film, length, NO)) break;
            usleep(1000);
        }
        // A picture handed to a film that is not ready for it ends the whole program.
        if (!film.picture.isReadyForMoreMediaData) { say(why, room, film.writer.error.localizedDescription ?: @"the sound broke off"); return 0; }
        CVPixelBufferRef buffer = NULL;
        CVPixelBufferPoolCreatePixelBuffer(NULL, film.frames, &buffer);
        if (!buffer) { say(why, room, film.writer.error.localizedDescription ?: @"there is no room for a frame"); return 0; }
        CVPixelBufferLockBaseAddress(buffer, 0);
        uint8_t *to = CVPixelBufferGetBaseAddress(buffer);
        size_t stride = CVPixelBufferGetBytesPerRow(buffer), row = film.width * kBytes;
        for (size_t y = 0; y < film.height; y++) memcpy(to + y * stride, frame + y * row, row);
        CVPixelBufferUnlockBaseAddress(buffer, 0);
        BOOL added = [film.adaptor appendPixelBuffer:buffer withPresentationTime:CMTimeMake(film.count, film.fps)];
        CVPixelBufferRelease(buffer);
        film.count += 1;
        added = added && addSound(film, length, NO);
        if (!added) say(why, room, film.writer.error.localizedDescription);
        return added;
    }
}

/// Finishes the file and lets go of it. `keep` is 0 to drop it instead.
int mere_film_close(void *handle, int keep, double length, char *why, size_t room) {
    @autoreleasepool {
        MereFilm *film = CFBridgingRelease(handle);
        if (!keep) { [film.writer cancelWriting]; return 1; }
        [film.picture markAsFinished];
        BOOL whole = addSound(film, length, YES);
        [film.writer endSessionAtSourceTime:CMTimeMake(film.count, film.fps)];
        dispatch_semaphore_t done = dispatch_semaphore_create(0);
        [film.writer finishWritingWithCompletionHandler:^{ dispatch_semaphore_signal(done); }];
        dispatch_semaphore_wait(done, DISPATCH_TIME_FOREVER);
        if (whole && film.writer.status == AVAssetWriterStatusCompleted) return 1;
        say(why, room, film.writer.error.localizedDescription ?: @"the sound broke off");
        return 0;
    }
}

// ---- Pictures ----

static CGImageRef openPicture(const char *path) {
    CGImageSourceRef source = CGImageSourceCreateWithURL((__bridge CFURLRef)fileURL(path), NULL);
    CGImageRef image = source ? CGImageSourceCreateImageAtIndex(source, 0, NULL) : NULL;
    if (source) CFRelease(source);
    return image;
}

int mere_picture_size(const char *path, size_t *width, size_t *height) {
    CGImageRef image = openPicture(path);
    if (!image) return 0;
    *width = CGImageGetWidth(image);
    *height = CGImageGetHeight(image);
    CGImageRelease(image);
    return 1;
}

/// Saves a piece of a picture as a PNG of the given size. Places count from the top left.
int mere_picture_piece(const char *path, double x, double y, double width, double height, size_t toWidth, size_t toHeight, const char *to) {
    @autoreleasepool {
        CGImageRef image = openPicture(path);
        if (!image) return 0;
        CGColorSpaceRef colors = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
        CGContextRef canvas = CGBitmapContextCreate(NULL, toWidth, toHeight, 8, 0, colors, (CGBitmapInfo)kCGImageAlphaNoneSkipLast);
        CGColorSpaceRelease(colors);
        BOOL saved = NO;
        if (canvas) {
            double across = toWidth / width, down = toHeight / height, whole = (double)CGImageGetHeight(image);
            CGContextSetInterpolationQuality(canvas, kCGInterpolationHigh);
            CGContextDrawImage(canvas, CGRectMake(-x * across, (y + height - whole) * down, CGImageGetWidth(image) * across, whole * down), image);
            CGImageRef piece = CGBitmapContextCreateImage(canvas);
            CGImageDestinationRef file = CGImageDestinationCreateWithURL((__bridge CFURLRef)fileURL(to), CFSTR("public.png"), 1, NULL);
            if (piece && file) {
                CGImageDestinationAddImage(file, piece, NULL);
                saved = CGImageDestinationFinalize(file);
            }
            if (file) CFRelease(file);
            if (piece) CGImageRelease(piece);
            CGContextRelease(canvas);
        }
        CGImageRelease(image);
        return saved;
    }
}

// ---- People ----

static CVPixelBufferRef wrap(const uint8_t *frame, size_t width, size_t height) {
    CVPixelBufferRef buffer = NULL;
    CVPixelBufferCreateWithBytes(NULL, width, height, kCVPixelFormatType_32BGRA, (void *)frame, width * kBytes, NULL, NULL, NULL, &buffer);
    return buffer;
}

/// The faces in a frame, eight numbers each, in pixels: left, top, right and
/// bottom, how far the lips are apart, how wide the mouth is, and its middle.
size_t mere_faces(const uint8_t *frame, size_t width, size_t height, double *into, size_t most) {
    @autoreleasepool {
        CVPixelBufferRef buffer = wrap(frame, width, height);
        if (!buffer) return 0;
        VNDetectFaceLandmarksRequest *request = [VNDetectFaceLandmarksRequest new];
        VNImageRequestHandler *handler = [[VNImageRequestHandler alloc] initWithCVPixelBuffer:buffer options:@{}];
        size_t count = 0;
        if ([handler performRequests:@[ request ] error:nil]) {
            for (VNFaceObservation *face in request.results) {
                if (count == most) break;
                CGRect box = face.boundingBox;
                double *out = into + count * 8;
                out[0] = box.origin.x * width;
                out[1] = (1 - box.origin.y - box.size.height) * height;
                out[2] = (box.origin.x + box.size.width) * width;
                out[3] = (1 - box.origin.y) * height;
                out[4] = out[5] = out[6] = out[7] = 0;
                VNFaceLandmarkRegion2D *lips = face.landmarks.innerLips, *outer = face.landmarks.outerLips;
                CGSize size = CGSizeMake(width, height);
                double low = INFINITY, high = -INFINITY, left = INFINITY, right = -INFINITY, top = -INFINITY, bottom = INFINITY;
                const CGPoint *points = [lips pointsInImageOfSize:size];
                for (NSUInteger i = 0; i < lips.pointCount; i++) { low = MIN(low, points[i].y); high = MAX(high, points[i].y); }
                points = [outer pointsInImageOfSize:size];
                for (NSUInteger i = 0; i < outer.pointCount; i++) { left = MIN(left, points[i].x); right = MAX(right, points[i].x); bottom = MIN(bottom, points[i].y); top = MAX(top, points[i].y); }
                if (high > low) out[4] = high - low;
                if (right > left) { out[5] = right - left; out[6] = (left + right) / 2; out[7] = height - (top + bottom) / 2; }
                count += 1;
            }
        }
        CVPixelBufferRelease(buffer);
        return count;
    }
}
