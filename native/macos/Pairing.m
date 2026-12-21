#import <Foundation/Foundation.h>
#import <IOBluetooth/IOBluetooth.h>
#import <CoreBluetooth/CoreBluetooth.h>

// Return an owned snapshot. An unavailable system directory is distinct from an empty one.
char *ahakey_paired_devices(void) {
    @autoreleasepool {
        NSArray *devices = [IOBluetoothDevice pairedDevices];
        if (!devices) return NULL;
        NSMutableArray *peers = [NSMutableArray array];
        for (IOBluetoothDevice *device in devices) {
            if (!device.isPaired || !device.addressString.length) continue;
            [peers addObject:@{@"address":device.addressString, @"name":device.name ?: @"",
                               @"connected":device.isConnected ? @YES : @NO}];
        }
        NSData *data = [NSJSONSerialization dataWithJSONObject:peers options:0 error:nil];
        NSString *json = [[NSString alloc] initWithData:data encoding:NSUTF8StringEncoding];
        return json ? strdup(json.UTF8String) : NULL;
    }
}

// btleplug exposes only NSError.localizedDescription on didFailToConnect.
bool ahakey_pairing_removed(const char *message) {
    @autoreleasepool {
        NSError *error = [NSError errorWithDomain:CBErrorDomain
                                             code:CBErrorPeerRemovedPairingInformation userInfo:nil];
        NSString *description = [NSString stringWithUTF8String:message];
        if ([error.localizedDescription isEqualToString:description]) return true;
        // A CBError may also contain a localized description supplied by the peer stack.
        NSString *label = [description stringByTrimmingCharactersInSet:
                           [NSCharacterSet characterSetWithCharactersInString:@".。 "]];
        return [@[@"peer removed pairing information", @"the peer has removed pairing information",
                  @"对端移除了配对信息", @"对端已移除配对信息"] containsObject:label.lowercaseString];
    }
}
