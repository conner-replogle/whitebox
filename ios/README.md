# ios: the Whitebox iPhone app

The only way to view a whitebox camera. Native Swift 6 / SwiftUI, iOS 26+.
Everything between the camera and the phone is end-to-end encrypted
([docs/security.md](../docs/security.md)); the cloud only relays.

```
Whitebox.xcodeproj    hand-written, folder-synced: new files in Whitebox/ are picked up
Whitebox-Info.plist   URL scheme whitebox:// (the rest is generated from build settings)
Whitebox/
  WhiteboxApp.swift   app entry, Face ID lock and app-switcher cover, root navigation
  Model/              AppModel (keys, cameras), CameraSession (hub + stream + control RPC),
                      PairingFlow (pair / join over a guest socket), PhotoStore
  WebRTC/             PeerConnection (the 4 m-lines + "control" channel), VideoView, FrameGrabber
  Views/              onboarding + scanning + pairing, home, camera screen, recordings,
                      devices (invite / approve / remove), photos, settings
WhiteboxKit/          Swift package, no UI and no WebRTC: keys (Secure Enclave), sealed
                      boxes (CryptoKit HPKE + ECDSA), the v2 protocol, links, hub client,
                      keychain. `swift test` runs on macOS.
```

## Build and run

Open `Whitebox.xcodeproj` in Xcode, pick your iPhone and Run (team 4VLGT28337,
automatic signing, bundle id `sh.whitebox.app`). From a terminal on the Mac:

```
cd ios/WhiteboxKit && swift test           # protocol fixtures + cross-language crypto vectors
cd ios && xcodebuild -project Whitebox.xcodeproj -scheme Whitebox \
  -destination 'platform=iOS Simulator,name=iPhone 18 Pro' build
```

Signing for a device needs the login keychain unlocked, so device builds over
SSH fail with `errSecInternalComponent`; build those from Xcode.

## Setting up and adding iPhones

1. **Set Up a Camera**: enter the Wi-Fi details and the app shows a code. A new
   camera is already looking for one; an owned camera needs its button held
   until it double-beeps (5 seconds), then let go. Hold the screen 20–30 cm from the lens; the camera
   chimes, joins Wi-Fi and this iPhone becomes its owner.
2. More iPhones: on an owner phone, **Devices → Add iPhone** shows an invite.
   The new phone scans it (or pastes the shared link), both phones show the
   same 8-digit code, and the owner approves with Face ID.

## Design notes

* One camera: the app opens straight into its live view. The hub socket and
  TURN credentials are warmed at launch, and the offer goes out as soon as the
  hub says hello.
* Live and recorded video stay mounted and crossfade, so switching modes never
  flashes black; the playhead runs at 30 fps between the camera's once-a-second
  position reports.
* The microphone is attached only while Talk is held, so the mic indicator is off
  the rest of the time.
* Photos are frames decoded on the phone, stored in the app with complete file
  protection, and leave it only when you share one.
* Keys live in the Secure Enclave (keychain fallback in the simulator) and are
  `WhenUnlockedThisDeviceOnly`: never backed up or synced. Losing the phone means
  pairing again; an owner can remove the lost one.
