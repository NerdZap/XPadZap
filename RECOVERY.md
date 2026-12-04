# Recovery: if an update stops or the controller won't work

This is what has worked in testing. It is not a guarantee.

## 1. Stay calm and stop
- Don't keep pressing Install Firmware over and over, and don't keep unplugging and replugging the controller.
- Controllers with batteries: if the light is stuck or it behaves oddly, hold the Xbox button until it switches off.
- A controller left in the middle of an update may still work for buttons and sticks, and may show an older firmware version. That is the "half-updated" state, and in our tests it was recoverable.
- Unplug the cable, wait ten seconds, plug it back in. **One more try with XPadZap is reasonable** (unless the app told you not to for your model): it checks every part of the firmware and only writes what is still missing. In our testing a Series controller left half-updated by a failed downgrade was finished this way by XPadZap itself. If it stops a second time, use one of the routes below instead.

## 2. Recover with another tool
Any of these puts the controller back on a working firmware. They are Microsoft's own tool, or ways of running it:
- **A Windows PC with Microsoft's Xbox Accessories app.** Install **Xbox Accessories** from the Microsoft Store, plug the controller into the PC with a **data** USB cable, open the app, and press **Update required** if it shows. It took about 4 minutes for the Series controller. Don't unplug it. When it says **Updated!**, press the Xbox button to check the controller connects normally. This recovered our Series test controller twice.
- **An Xbox console.** An Xbox console can update a connected controller's firmware too; Microsoft's support pages describe how. We have not tested this route.
- **A Steam Deck or SteamOS handheld:** run the same Windows app with NerdZap's **WinZapGo** (dual-boot Windows) or **DeckVM** (Windows in a virtual machine). See [WinZapGo](https://nerdzap.com/tools/winzapgo/) and [DeckVM](https://nerdzap.com/tools/deckvm/).

## 3. If the app doesn't show the controller
- Try another data cable and a different USB port on the PC. Charge-only cables don't work.
- Close other programs that use game controllers.
- Unplug, wait ten seconds, plug in again.
- If the controller is completely dead (no light, never appears in Windows even as an unknown device), it may need replacing. Please report it.

## 4. Tell us
Send the information listed under "Reporting a problem" in the README, especially the log and the trace file. Recovery stories help us as much as failures.
