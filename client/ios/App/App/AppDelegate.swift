import UIKit
import Capacitor
import UserNotifications

/// Captures cold-launch notification responses before Capacitor installs its
/// NotificationRouter during SceneDelegate.willConnectTo, then flushes them
/// once PushNotificationsPlugin has loaded.
final class NotificationLaunchBridge: NSObject, UNUserNotificationCenterDelegate {
    static let shared = NotificationLaunchBridge()

    private let lock = NSLock()
    private var pending: [UNNotificationResponse] = []
    private var seenIdentifiers: Set<String> = []
    private weak var bridge: CAPBridgeProtocol?

    func installEarlyDelegate() {
        let center = UNUserNotificationCenter.current()
        if center.delegate == nil {
            center.delegate = self
        }
    }

    func capture(_ response: UNNotificationResponse) {
        let forwardTo: CAPBridgeProtocol?
        lock.lock()
        let identifier = response.notification.request.identifier
        guard seenIdentifiers.insert(identifier).inserted else {
            lock.unlock()
            return
        }
        if let bridge = self.bridge {
            forwardTo = bridge
        } else {
            pending.append(response)
            forwardTo = nil
        }
        lock.unlock()

        if let forwardTo = forwardTo {
            Self.dispatch(response, to: forwardTo)
        }
    }

    func flush(to bridge: CAPBridgeProtocol?) {
        guard let bridge = bridge else { return }
        lock.lock()
        self.bridge = bridge
        let responses = pending
        pending.removeAll()
        lock.unlock()

        for response in responses {
            Self.dispatch(response, to: bridge)
        }
    }

    private static func shouldForwardToPushHandler(_ response: UNNotificationResponse) -> Bool {
        let request = response.notification.request
        if request.trigger?.isKind(of: UNPushNotificationTrigger.self) == true {
            return true
        }
        let userInfo = request.content.userInfo
        return userInfo["conversationId"] is String || userInfo["aps"] != nil
    }

    private static func dispatch(_ response: UNNotificationResponse, to bridge: CAPBridgeProtocol) {
        guard shouldForwardToPushHandler(response) else { return }
        let forward = {
            bridge.notificationRouter.pushNotificationHandler?.didReceive(response: response)
        }
        if Thread.isMainThread {
            forward()
        } else {
            DispatchQueue.main.async(execute: forward)
        }
    }

    func userNotificationCenter(_ center: UNUserNotificationCenter,
                                willPresent notification: UNNotification,
                                withCompletionHandler completionHandler: @escaping (UNNotificationPresentationOptions) -> Void) {
        completionHandler([.banner, .list, .sound, .badge])
    }

    func userNotificationCenter(_ center: UNUserNotificationCenter,
                                didReceive response: UNNotificationResponse,
                                withCompletionHandler completionHandler: @escaping () -> Void) {
        capture(response)
        completionHandler()
    }
}

@UIApplicationMain
class AppDelegate: UIResponder, UIApplicationDelegate {

    var window: UIWindow?
    // Main-thread, in-memory state; never persisted or logged.
    static var pushRevision = 0
    static var pushToken: String?
    static var pushFailed = false

    func application(_ application: UIApplication, didFinishLaunchingWithOptions launchOptions: [UIApplication.LaunchOptionsKey: Any]?) -> Bool {
        NotificationLaunchBridge.shared.installEarlyDelegate()
        return true
    }

    func applicationWillResignActive(_ application: UIApplication) {
        // Sent when the application is about to move from active to inactive state. This can occur for certain types of temporary interruptions (such as an incoming phone call or SMS message) or when the user quits the application and it begins the transition to the background state.
        // Use this method to pause ongoing tasks, disable timers, and invalidate graphics rendering callbacks. Games should use this method to pause the game.
    }

    func applicationDidEnterBackground(_ application: UIApplication) {
        // Use this method to release shared resources, save user data, invalidate timers, and store enough application state information to restore your application to its current state in case it is terminated later.
        // If your application supports background execution, this method is called instead of applicationWillTerminate: when the user quits.
    }

    func applicationWillEnterForeground(_ application: UIApplication) {
        // Called as part of the transition from the background to the active state; here you can undo many of the changes made on entering the background.
    }

    func applicationDidBecomeActive(_ application: UIApplication) {
        // Restart any tasks that were paused (or not yet started) while the application was inactive. If the application was previously in the background, optionally refresh the user interface.
    }

    func applicationWillTerminate(_ application: UIApplication) {
        // Called when the application is about to terminate. Save data if appropriate. See also applicationDidEnterBackground:.
    }

    func application(_ application: UIApplication,
                     configurationForConnecting connectingSceneSession: UISceneSession,
                     options: UIScene.ConnectionOptions) -> UISceneConfiguration {
        let config = UISceneConfiguration(name: "Default Configuration",
                                          sessionRole: connectingSceneSession.role)
        config.delegateClass = SceneDelegate.self
        return config
    }
    func application(_ application: UIApplication, didRegisterForRemoteNotificationsWithDeviceToken deviceToken: Data) {
        Self.pushRevision += 1
        Self.pushToken = deviceToken.map { String(format: "%02x", $0) }.joined()
        Self.pushFailed = false
        NotificationCenter.default.post(name: .capacitorDidRegisterForRemoteNotifications, object: deviceToken)
    }
    func application(_ application: UIApplication, didFailToRegisterForRemoteNotificationsWithError error: Error) {
        Self.pushRevision += 1
        Self.pushToken = nil
        Self.pushFailed = true
        NotificationCenter.default.post(name: .capacitorDidFailToRegisterForRemoteNotifications, object: error)
    }

}
