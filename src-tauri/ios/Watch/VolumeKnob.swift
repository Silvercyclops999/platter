// The Digital Crown turns the iPhone's volume: Apple's volume control,
// set to the paired iPhone, holding the crown. The system changes the
// volume itself; Platter never sees or sets the number.

import SwiftUI
import WatchKit

struct PhoneVolume: WKInterfaceObjectRepresentable {
    func makeWKInterfaceObject(context: Context) -> WKInterfaceVolumeControl {
        let control = WKInterfaceVolumeControl(origin: .companion)
        control.setTintColor(UIColor(red: 0xCD / 255, green: 0xAE / 255, blue: 0x6E / 255, alpha: 1))
        DispatchQueue.main.async { control.focus() }
        return control
    }

    func updateWKInterfaceObject(_ control: WKInterfaceVolumeControl, context: Context) {}
}
