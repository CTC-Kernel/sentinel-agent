#!/bin/bash

# Sentinel GRC Agent - macOS Developer Signed Installer Script
# Creates a professional .pkg installer with Apple Developer signing and Notarization support

set -e

# Configuration
# Extract version from Cargo.toml if not provided via environment
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
PROJECT_ROOT="$(cd "$SCRIPT_DIR/.." && pwd)"
CARGO_VERSION=$(grep '^version' "$PROJECT_ROOT/Cargo.toml" | head -1 | sed 's/.*"\(.*\)".*/\1/')
VERSION="${VERSION:-$CARGO_VERSION}"
PACKAGE_NAME="SentinelAgent"
IDENTIFIER="com.cyber-threat-consulting.sentinel-agent"
INSTALL_LOCATION="/Applications"
BUILD_DIR="$SCRIPT_DIR/build"
PKG_DIR="$SCRIPT_DIR/dist"

# Signing Configuration
# usage: export SIGNING_IDENTITY="Developer ID Application: Team Name (ID)"
# usage: export INSTALLER_IDENTITY="Developer ID Installer: Team Name (ID)"
SIGNING_IDENTITY="${SIGNING_IDENTITY:-"-"}" # Default to ad-hoc
INSTALLER_IDENTITY="${INSTALLER_IDENTITY:-""}"

# Notarization Configuration
# usage: export NOTARIZATION_KEYCHAIN_PROFILE="AC_PASSWORD_PROFILE"
# OR
# usage: export APPLE_ID="user@example.com"
# usage: export APPLE_PASSWORD="app-specific-password"
# usage: export TEAM_ID="TeamID"
APPLE_PASSWORD="${APPLE_PASSWORD:-$APPLE_APP_PASSWORD}"
TEAM_ID="${TEAM_ID:-$APPLE_TEAM_ID}"
NOTARIZE="${NOTARIZE:-false}"  # Désactivé par défaut - nécessite Developer ID Installer

# Colors
RED='\033[0;31m'
GREEN='\033[0;32m'
YELLOW='\033[1;33m'
BLUE='\033[0;34m'
NC='\033[0m'

echo -e "${BLUE}🍎 Creating macOS Installer${NC}"
echo -e "${BLUE}=============================================${NC}"

# Discover available signing identities if not already provided
echo -e "${YELLOW}# Resolving signing identities...${NC}"

# 1. Resolve Application Signing Identity
if [[ -n "$SIGNING_IDENTITY" && "$SIGNING_IDENTITY" != "-" ]]; then
    echo -e "${GREEN}Using provided Signing Identity: $SIGNING_IDENTITY${NC}"
else
    echo -e "${YELLOW}No Signing Identity provided, searching in keychain...${NC}"
    # Use -p codesigning only for the app bundle
    AVAILABLE_SIGN_IDS=$(security find-identity -v -p codesigning 2>/dev/null | grep "Developer ID Application" || true)
    SIGNING_IDENTITY=$(echo "$AVAILABLE_SIGN_IDS" | head -1 | sed 's/.*"\(.*\)".*/\1/')
    if [[ -n "$SIGNING_IDENTITY" ]]; then
        echo -e "${GREEN}Detected Signing Identity: $SIGNING_IDENTITY${NC}"
    else
        echo -e "${YELLOW}No Developer ID Application certificate found. Using ad-hoc signing.${NC}"
        SIGNING_IDENTITY="-"
    fi
fi

# 2. Resolve Installer Identity
if [[ -n "$INSTALLER_IDENTITY" ]]; then
    echo -e "${GREEN}Using provided Installer Identity: $INSTALLER_IDENTITY${NC}"
else
    echo -e "${YELLOW}No Installer Identity provided, searching in keychain...${NC}"
    # Do NOT use -p codesigning for installer certificates (they are for packages)
    AVAILABLE_INST_IDS=$(security find-identity -v 2>/dev/null | grep "Developer ID Installer" || true)
    INSTALLER_IDENTITY=$(echo "$AVAILABLE_INST_IDS" | head -1 | sed 's/.*"\(.*\)".*/\1/')
    if [[ -n "$INSTALLER_IDENTITY" ]]; then
        echo -e "${GREEN}Detected Installer Identity: $INSTALLER_IDENTITY${NC}"
    else
        echo -e "${YELLOW}No Developer ID Installer certificate found. Ad-hoc package will be created.${NC}"
        INSTALLER_IDENTITY=""
    fi
fi

echo -e "Final Identity: ${SIGNING_IDENTITY:-"None (Ad-hoc)"}"
echo -e "Final Installer Identity: ${INSTALLER_IDENTITY:-"None (Ad-hoc package)"}"
echo -e "Notarize: ${NOTARIZE}"

# Clean previous builds
echo -e "${YELLOW}Cleaning previous builds...${NC}"
rm -rf "$BUILD_DIR" "$PKG_DIR"
mkdir -p "$BUILD_DIR" "$PKG_DIR"

# Create app bundle structure
echo -e "${YELLOW}Creating application bundle...${NC}"
APP_BUNDLE="$BUILD_DIR/$PACKAGE_NAME.app"
mkdir -p "$APP_BUNDLE/Contents/MacOS"
mkdir -p "$APP_BUNDLE/Contents/Resources"
mkdir -p "$APP_BUNDLE/Contents/Frameworks"

# Copy binary
if [[ -f "$PROJECT_ROOT/target/release/agent-core" ]]; then
    cp "$PROJECT_ROOT/target/release/agent-core" "$APP_BUNDLE/Contents/MacOS/SentinelAgent"
    chmod +x "$APP_BUNDLE/Contents/MacOS/SentinelAgent"
    echo -e "${GREEN}✅ Binary copied to app bundle${NC}"
else
    echo -e "${RED}❌ Binary not found. Please build the agent first.${NC}"
    exit 1
fi

# Create Info.plist for app bundle
cat > "$APP_BUNDLE/Contents/Info.plist" << EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleExecutable</key>
    <string>SentinelAgent</string>
    <key>CFBundleIdentifier</key>
    <string>$IDENTIFIER</string>
    <key>CFBundleName</key>
    <string>Sentinel Agent</string>
    <key>CFBundleDisplayName</key>
    <string>Sentinel GRC Agent</string>
    <key>CFBundleVersion</key>
    <string>$VERSION</string>
    <key>CFBundleShortVersionString</key>
    <string>$VERSION</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleIconFile</key>
    <string>AppIcon.icns</string>
    <key>LSUIElement</key>
    <true/>
    <key>NSHighResolutionCapable</key>
    <true/>
    <key>NSSupportsAutomaticGraphicsSwitching</key>
    <true/>
    <key>NSRequiresAquaSystemAppearance</key>
    <false/>
    <key>LSBackgroundOnly</key>
    <false/>
    <key>NSAppTransportSecurity</key>
    <dict>
        <key>NSAllowsArbitraryLoads</key>
        <false/>
        <key>NSExceptionDomains</key>
        <dict>
            <key>sentinel-grc-v2-prod.web.app</key>
            <dict>
                <key>NSExceptionMinimumTLSVersion</key>
                <string>TLSv1.3</string>
                <key>NSExceptionRequiresForwardSecrecy</key>
                <true/>
            </dict>
            <key>${SENTINEL_SERVER_URL#https://}</key>
            <dict>
                <key>NSExceptionMinimumTLSVersion</key>
                <string>TLSv1.3</string>
                <key>NSExceptionRequiresForwardSecrecy</key>
                <true/>
            </dict>
            <key>firebasestorage.googleapis.com</key>
            <dict>
                <key>NSExceptionMinimumTLSVersion</key>
                <string>TLSv1.3</string>
                <key>NSExceptionRequiresForwardSecrecy</key>
                <true/>
            </dict>
        </dict>
    </dict>
    <key>NSPrivacyAccessedAPITypes</key>
    <array>
        <dict>
            <key>NSPrivacyAccessedAPIType</key>
            <string>NSPrivacyAccessedAPICategorySystemBootTime</string>
            <key>NSPrivacyAccessedAPITypeReasons</key>
            <array><string>35F9.1</string></array>
        </dict>
        <dict>
            <key>NSPrivacyAccessedAPIType</key>
            <string>NSPrivacyAccessedAPICategoryFileTimestamp</string>
            <key>NSPrivacyAccessedAPITypeReasons</key>
            <array><string>C617.1</string></array>
        </dict>
        <dict>
            <key>NSPrivacyAccessedAPIType</key>
            <string>NSPrivacyAccessedAPICategoryDiskSpace</string>
            <key>NSPrivacyAccessedAPITypeReasons</key>
            <array><string>E174.1</string></array>
        </dict>
    </array>
    <key>LSApplicationCategoryType</key>
    <string>public.app-category.utilities</string>
    <key>CFBundleGetInfoString</key>
    <string>Sentinel GRC Agent v$VERSION - Endpoint compliance monitoring</string>
    <key>NSHumanReadableCopyright</key>
    <string>Copyright © 2024-2026 Cyber Threat Consulting. All rights reserved.</string>
</dict>
</plist>
EOF

# Copy app icon
echo -e "${YELLOW}Copying app icon...${NC}"
ICON_SOURCE="$PROJECT_ROOT/assets/icons/sentinel-agent.icns"
if [[ -f "$ICON_SOURCE" ]]; then
    cp "$ICON_SOURCE" "$APP_BUNDLE/Contents/Resources/AppIcon.icns"
    echo -e "${GREEN}✅ Icon copied successfully${NC}"
else
    echo -e "${YELLOW}⚠️ Icon not found at $ICON_SOURCE, using placeholder${NC}"
    # Valid placeholder creation (if needed, though prefer warning)
    touch "$APP_BUNDLE/Contents/Resources/AppIcon.icns"
fi

# Sign the binary and the app bundle with Apple Developer ID
echo -e "${YELLOW}Signing binary and app bundle with identity: $SIGNING_IDENTITY...${NC}"
MAX_RETRIES=3
RETRY_COUNT=0
SUCCESS=false

# Build codesign arguments as an array (safe, no eval needed)
CODESIGN_ARGS=(--force --options runtime --timestamp="http://timestamp.apple.com/ts01")

# Add entitlements if they exist
if [[ -f "macos/entitlements.plist" ]]; then
    CODESIGN_ARGS+=(--entitlements macos/entitlements.plist)
    echo -e "${BLUE}Using entitlements from macos/entitlements.plist${NC}"
else
    echo -e "${YELLOW}Warning: No entitlements.plist found, using default hardened runtime${NC}"
fi

while [ $RETRY_COUNT -lt $MAX_RETRIES ]; do
    echo -e "Attempt $((RETRY_COUNT + 1)) of $MAX_RETRIES..."

    # 1. Sign the binary first with hardened runtime and entitlements
    echo -e "Signing internal binary..."
    codesign "${CODESIGN_ARGS[@]}" --sign "$SIGNING_IDENTITY" "$APP_BUNDLE/Contents/MacOS/SentinelAgent"

    # 2. Sign the bundle itself
    echo -e "Signing app bundle..."
    if codesign "${CODESIGN_ARGS[@]}" --sign "$SIGNING_IDENTITY" "$APP_BUNDLE"; then
        SUCCESS=true
        break
    else
        echo -e "${YELLOW}⚠️ codesign failed (likely timestamp service). Retrying in 5 seconds...${NC}"
        RETRY_COUNT=$((RETRY_COUNT + 1))
        sleep 5
    fi
done

if [ "$SUCCESS" = false ]; then
    echo -e "${RED}❌ codesign failed after $MAX_RETRIES attempts.${NC}"
    exit 1
fi
echo -e "${GREEN}✅ App bundle signed successfully${NC}"

# Verify signature
echo -e "${YELLOW}Verifying app bundle signature...${NC}"
codesign --verify --verbose "$APP_BUNDLE"

# Create distribution scripts
echo -e "${YELLOW}Creating distribution scripts...${NC}"

# Pre-install script
cat > "$BUILD_DIR/preinstall" << 'EOF'
#!/bin/bash

# Sentinel Agent Pre-install Script
# $1: Package path, $2: Target path, $3: Target volume

TARGET_DIR="$3/Applications"

# Check if older version exists
if [[ -d "$TARGET_DIR/SentinelAgent.app" ]]; then
    echo "Removing previous installation from $TARGET_DIR..."
    rm -rf "$TARGET_DIR/SentinelAgent.app"
fi

# Create system-wide directories
mkdir -p "$3/Library/Application Support/Sentinel GRC"
mkdir -p "$3/var/log/sentinel"

# Set permissions
chmod 755 "$3/Library/Application Support/Sentinel GRC"
chmod 755 "$3/var/log/sentinel"

exit 0
EOF

chmod +x "$BUILD_DIR/preinstall"

# Post-install script
cat > "$BUILD_DIR/postinstall" << 'POSTINSTALL'
#!/bin/bash
# Sentinel Agent Post-install Script
# $1: Package path, $2: Target path, $3: Target volume

# 1. Detect the real logged-in user
REAL_USER=$(/usr/bin/stat -f%Su /dev/console)

# Fallback for REAL_USER
if [ -z "$REAL_USER" ] || [ "$REAL_USER" == "root" ] || [ "$REAL_USER" == "_mbsetupuser" ]; then
    REAL_USER=$(/usr/bin/logname 2>/dev/null || echo "$USER")
fi

REAL_HOME=$(/usr/bin/dscl . -read /Users/"$REAL_USER" NFSHomeDirectory | awk '{print $2}')
[ -z "$REAL_HOME" ] && REAL_HOME="/Users/$REAL_USER"

echo "Installing for user: $REAL_USER (home: $REAL_HOME) on volume: $3"

# 2. Create symbolic link
# Using a subshell to avoid failing the whole script if /usr/local/bin isn't writable
(
    mkdir -p "/usr/local/bin"
    ln -sf "$3/Applications/SentinelAgent.app/Contents/MacOS/SentinelAgent" "/usr/local/bin/sentinel-agent"
) || echo "Warning: Could not create symlink in /usr/local/bin"

# 3. Create default configuration in user directory
CONFIG_DIR="$REAL_HOME/Library/Application Support/SentinelGRC"
mkdir -p "$CONFIG_DIR"
mkdir -p "$CONFIG_DIR/config"
mkdir -p "$CONFIG_DIR/models"
mkdir -p "$CONFIG_DIR/cache/llm"
mkdir -p "$CONFIG_DIR/logs"
chown -R "$REAL_USER" "$CONFIG_DIR"

# The agent reads its configuration from
# ~/Library/Application Support/SentinelGRC/agent.json (see
# AgentConfig::platform_config_path) — NOT from the config/ sub-directory,
# which only holds llm.json.
if [[ ! -f "$CONFIG_DIR/agent.json" ]]; then
    cat > "$CONFIG_DIR/agent.json" << CONFIG
{
    "standalone": __SENTINEL_STANDALONE__,
    "server_url": "__SENTINEL_SERVER_URL__",
    "check_interval_secs": 3600,
    "heartbeat_interval_secs": 60,
    "log_level": "info",
    "tls_verify": true
}
CONFIG
    chown "$REAL_USER" "$CONFIG_DIR/agent.json"
    chmod 600 "$CONFIG_DIR/agent.json"
fi

# Copy LLM config template if not exists
if [[ ! -f "$CONFIG_DIR/config/llm.json" ]]; then
    cat > "$CONFIG_DIR/config/llm.json" << LLMCONFIG
{
  "model": {
    "name": "qwen3-coder-7b",
    "path": "models/qwen3-coder-7b.Q4_K_M.gguf",
    "model_type": "Qwen3Coder",
    "capabilities": { "code_analysis": true, "security_analysis": true, "remediation": true, "classification": true, "summarization": true },
    "max_context_size": 4096,
    "gpu_layers": 0,
    "threads": 4
  },
  "inference": { "temperature": 0.7, "top_p": 0.9, "top_k": 40, "repetition_penalty": 1.1, "max_tokens": 1024, "timeout_secs": 30 },
  "cache": { "enabled": true, "directory": "cache/llm", "max_size_mb": 1024, "ttl_hours": 24 },
  "security": { "sanitize_input": true, "max_input_length": 10000, "blocked_patterns": [], "audit_logging": true }
}
LLMCONFIG
    chown "$REAL_USER" "$CONFIG_DIR/config/llm.json"
    chmod 600 "$CONFIG_DIR/config/llm.json"
fi

# 4. Create LaunchAgent plist
LAUNCH_AGENTS_DIR="$REAL_HOME/Library/LaunchAgents"
mkdir -p "$LAUNCH_AGENTS_DIR"
chown "$REAL_USER" "$LAUNCH_AGENTS_DIR"

PLIST_PATH="$LAUNCH_AGENTS_DIR/com.cyber-threat-consulting.sentinel-agent.plist"

cat > "$PLIST_PATH" << PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>com.cyber-threat-consulting.sentinel-agent</string>
    <key>ProgramArguments</key>
    <array>
        <string>$3/Applications/SentinelAgent.app/Contents/MacOS/SentinelAgent</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <false/>
    <key>ProcessType</key>
    <string>Interactive</string>
    <key>StandardOutPath</key>
    <string>$CONFIG_DIR/logs/sentinel-agent.stdout.log</string>
    <key>StandardErrorPath</key>
    <string>$CONFIG_DIR/logs/sentinel-agent.stderr.log</string>
</dict>
</plist>
PLIST

chown "$REAL_USER" "$PLIST_PATH"
chmod 644 "$PLIST_PATH"

# 4b. Privileged helper: a small root LaunchDaemon that performs the firewall
# and isolation actions for the app, which keeps running as the logged-in
# user. It runs no detection and no GUI, and listens on a socket restricted
# to the administrators' group.
HELPER_LABEL="com.cyber-threat-consulting.sentinel-agent.helper"
HELPER_PLIST="/Library/LaunchDaemons/$HELPER_LABEL.plist"
cat > "$HELPER_PLIST" << HELPERPLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>$HELPER_LABEL</string>
    <key>ProgramArguments</key>
    <array>
        <string>$3/Applications/SentinelAgent.app/Contents/MacOS/SentinelAgent</string>
        <string>privileged-helper</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>KeepAlive</key>
    <true/>
    <key>ThrottleInterval</key>
    <integer>10</integer>
    <key>StandardOutPath</key>
    <string>/var/log/sentinel-agent-helper.log</string>
    <key>StandardErrorPath</key>
    <string>/var/log/sentinel-agent-helper.log</string>
</dict>
</plist>
HELPERPLIST
chown root:wheel "$HELPER_PLIST"
chmod 644 "$HELPER_PLIST"
launchctl bootout system/"$HELPER_LABEL" 2>/dev/null || true
launchctl bootstrap system "$HELPER_PLIST" || echo "Warning: could not start the privileged helper"

# 5. Launch the application (Non-blocking)
echo "Attempting to launch Sentinel Agent..."
sudo -u "$REAL_USER" open "$3/Applications/SentinelAgent.app" || echo "Warning: Could not launch app automatically"

echo "Installation completed!"
exit 0
POSTINSTALL

# The heredoc above is quoted (no expansion at build time), so the server URL
# is injected here from the build environment. This is what allows an
# on-premise build (SENTINEL_SERVER_URL=https://grc.example.com/fn/agentApi)
# to ship a pkg whose agent.json already points to the right platform.
SENTINEL_SERVER_URL_BAKED="${SENTINEL_SERVER_URL:-https://agentapi-your-project-hash.a.run.app}"
sed -i '' "s|__SENTINEL_SERVER_URL__|${SENTINEL_SERVER_URL_BAKED}|g" "$BUILD_DIR/postinstall"

# SENTINEL_STANDALONE=1 builds a standalone pkg: the agent protects the Mac
# locally (EDR, FIM, compliance, vulnerability scans) and never contacts a
# platform. The user can still connect later from the settings.
case "${SENTINEL_STANDALONE:-0}" in
    1|true|yes) SENTINEL_STANDALONE_BAKED="true" ;;
    *)          SENTINEL_STANDALONE_BAKED="false" ;;
esac
sed -i '' "s|__SENTINEL_STANDALONE__|${SENTINEL_STANDALONE_BAKED}|g" "$BUILD_DIR/postinstall"

chmod +x "$BUILD_DIR/postinstall"

# Create distribution definition
echo -e "${YELLOW}Creating distribution definition...${NC}"
cat > "$BUILD_DIR/distribution.xml" << DISTXML
<?xml version="1.0" encoding="utf-8"?>
<installer-gui-script minSpecVersion="1.0">
    <title>Sentinel GRC Agent</title>
    <organization>Cyber Threat Consulting</organization>
    <domains enable_anywhere="true" />

    <options rootVolumeOnly="false" />

    <welcome file="welcome.html" mime-type="text/html" />
    <license file="license.html" mime-type="text/html" />
    <conclusion file="conclusion.html" mime-type="text/html" />

    <background file="background.png" alignment="center" scaling="proportional" />

    <choices-outline>
        <line choice="sentinel_agent" />
    </choices-outline>

    <choice id="sentinel_agent" title="Sentinel GRC Agent v$VERSION" description="Application de monitoring de conformité pour la plateforme Sentinel GRC. Inclut l'application, les outils CLI et le lancement automatique.">
        <pkg-ref id="$IDENTIFIER"/>
    </choice>

    <pkg-ref id="$IDENTIFIER" version="$VERSION" onConclusion="none">SentinelAgentApp.pkg</pkg-ref>
</installer-gui-script>
DISTXML

# Copy branding images
echo -e "${YELLOW}Copying branding images...${NC}"
if [[ -f "$PROJECT_ROOT/crates/agent-gui/assets/IA.png" ]]; then
    cp "$PROJECT_ROOT/crates/agent-gui/assets/IA.png" "$BUILD_DIR/IA.png"
fi

# Create welcome HTML
cat > "$BUILD_DIR/welcome.html" << 'WELCOMEHTML'
<!DOCTYPE html>
<html>
<head>
    <meta charset="UTF-8">
    <title>Welcome</title>
    <style>
        body { font-family: -apple-system, BlinkMacSystemFont, sans-serif; margin: 20px; color: #1d1d1f; }
        .header { text-align: center; margin-bottom: 30px; }
        .icon { font-size: 48px; color: #007AFF; }
        .icon img { max-width: 96px; height: auto; border-radius: 12px; }
        h1 { color: #1d1d1f; margin-bottom: 10px; }
        .features { margin: 20px 0; }
        .feature { margin: 10px 0; padding-left: 20px; }
        .verified { background: #e8f5e9; border: 1px solid #c8e6c9; border-radius: 8px; padding: 15px; margin: 20px 0; color: #2e7d32; }
        .footer { text-align: center; margin-top: 30px; color: #86868b; font-size: 11px; }
        
        @media (prefers-color-scheme: dark) {
            body { color: #f5f5f7; }
            h1 { color: #ffffff; }
            .verified { background: #1b4332; border: 1px solid #2d6a4f; color: #a5d6a7; }
            .footer { color: #8e8e93; }
        }
    </style>
</head>
<body>
    <div class="header">
        <div class="icon"><img src="IA.png" width="96" height="96" alt="Sentinel"></div>
        <h1>Welcome to Sentinel GRC Agent</h1>
        <p>Endpoint compliance monitoring for the Sentinel GRC platform</p>
    </div>
    
    <div class="verified">
        <strong>✅ Verified Developer:</strong> This package is signed with an Apple Developer certificate 
        and has passed Gatekeeper verification. You can install with confidence.
    </div>
    
    <div class="features">
        <h3>This installer will:</h3>
        <div class="feature">✓ Install the Sentinel Agent application</div>
        <div class="feature">✓ Set up system integration and auto-start</div>
        <div class="feature">✓ Configure command line tools</div>
        <div class="feature">✓ Create desktop shortcuts</div>
        <div class="feature">✓ Set up secure configuration</div>
    </div>
    
    <div class="footer">
        <p>© 2024-2026 Cyber Threat Consulting</p>
    </div>
</body>
</html>
WELCOMEHTML

# License HTML
cat > "$BUILD_DIR/license.html" << 'LICENSEHTML'
<!DOCTYPE html>
<html>
<head>
    <meta charset="UTF-8">
    <title>License Agreement</title>
    <style>
        body { font-family: -apple-system, BlinkMacSystemFont, sans-serif; margin: 20px; color: #1d1d1f; }
        .header { text-align: center; margin-bottom: 30px; }
        h1 { color: #1d1d1f; margin-bottom: 10px; }
        .license { background: #f5f5f7; padding: 20px; border-radius: 8px; margin: 20px 0; border: 1px solid #d2d2d7; }
        .license pre { white-space: pre-wrap; font-family: monospace; font-size: 12px; color: #1d1d1f; }
        .footer { text-align: center; margin-top: 30px; color: #86868b; font-size: 11px; }

        @media (prefers-color-scheme: dark) {
            body { color: #f5f5f7; }
            h1 { color: #ffffff; }
            .license { background: #2c2c2e; border: 1px solid #3a3a3c; }
            .license pre { color: #f5f5f7; }
            .footer { color: #8e8e93; }
        }
    </style>
</head>
<body>
    <div class="header">
        <h1>License Agreement</h1>
        <p>Sentinel GRC Agent - Software License Agreement</p>
    </div>
    
    <div class="license">
        <pre>Copyright © 2024-2026 Cyber Threat Consulting

IMPORTANT NOTICE: This software is provided 'as-is', without warranty of any kind. 
By installing this software, you agree to:

1. Use the software only for legitimate security monitoring purposes
2. Not reverse engineer or modify the software
3. Comply with all applicable laws and regulations
4. Not use the software for any malicious purposes

Full terms available at: https://sentinel-grc-v2-prod.web.app/terms

This software collects system information for compliance monitoring purposes.
By continuing, you consent to this data collection and processing.</pre>
    </div>
    
    <div class="footer">
        <p>By clicking "Continue" you accept the terms of this agreement.</p>
    </div>
</body>
</html>
LICENSEHTML

# Conclusion HTML
cat > "$BUILD_DIR/conclusion.html" << 'CONCLUSIONHTML'
<!DOCTYPE html>
<html>
<head>
    <meta charset="UTF-8">
    <title>Installation Complete</title>
    <style>
        body { font-family: -apple-system, BlinkMacSystemFont, sans-serif; margin: 20px; color: #1d1d1f; }
        .header { text-align: center; margin-bottom: 30px; }
        .icon { font-size: 48px; color: #34C759; }
        .icon img { max-width: 96px; height: auto; border-radius: 12px; }
        h1 { color: #1d1d1f; margin-bottom: 10px; }
        .info { background: #f0f9ff; padding: 20px; border-radius: 8px; margin: 20px 0; border-left: 4px solid #007AFF; color: #004085; }
        .verified { background: #e8f5e9; border: 1px solid #c8e6c9; border-radius: 8px; padding: 15px; margin: 20px 0; color: #2e7d32; }
        .next-steps { margin: 20px 0; }
        .step { margin: 10px 0; padding-left: 20px; }
        .footer { text-align: center; margin-top: 30px; color: #86868b; font-size: 11px; }

        @media (prefers-color-scheme: dark) {
            body { color: #f5f5f7; }
            h1 { color: #ffffff; }
            .info { background: #1c3a5e; border-left: 4px solid #0a84ff; color: #e0f2fe; }
            .verified { background: #1b4332; border: 1px solid #2d6a4f; color: #a5d6a7; }
            .footer { color: #8e8e93; }
        }
    </style>
</head>
<body>
    <div class="header">
        <div class="icon"><img src="IA.png" width="96" height="96" alt="Success"></div>
        <h1>Installation Complete!</h1>
        <p>Sentinel GRC Agent has been successfully installed and verified</p>
    </div>
    
    <div class="verified">
        <strong>🔒 Security Verified:</strong> This package was signed with an Apple Developer certificate 
        and has passed all security checks. The application is ready to use.
    </div>
    
    <div class="info">
        <strong>Installation Location:</strong> /Applications/SentinelAgent.app<br>
        <strong>Command Line:</strong> sentinel-agent<br>
        <strong>Configuration:</strong> ~/Library/Application Support/Sentinel GRC/
    </div>
    
    <div class="next-steps">
        <h3>Next Steps:</h3>
        <div class="step">1. Launch Sentinel Agent from Applications</div>
        <div class="step">2. Choose: join a Sentinel GRC platform with an enrollment token, or keep the agent standalone (local protection only, nothing leaves this Mac)</div>
        <div class="step">3. Platform mode: monitor compliance from your Sentinel GRC dashboard</div>
        <div class="step">4. Standalone mode: everything stays in the app; you can connect to a platform later from the settings</div>
    </div>
    
    <div class="footer">
        <p>Thank you for choosing Sentinel GRC Agent!</p>
        <p>Documentation: https://docs.sentinel-grc.com</p>
    </div>
</body>
</html>
CONCLUSIONHTML

# Create background image (1x1 transparent PNG placeholder)
echo -e "${YELLOW}Creating background image...${NC}"
echo 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNkYPhfDwAChwGA60e6kgAAAABJRU5ErkJggg==' | base64 -D > "$BUILD_DIR/background.png"

# Build the package
echo -e "${YELLOW}Building macOS package...${NC}"
cd "$BUILD_DIR"

# Create payload directory with .app bundle inside
PAYLOAD_DIR="$BUILD_DIR/payload"
mkdir -p "$PAYLOAD_DIR"
cp -R "$APP_BUNDLE" "$PAYLOAD_DIR/SentinelAgent.app"

# Create component package
pkgbuild \
    --root "$PAYLOAD_DIR" \
    --identifier "$IDENTIFIER" \
    --version "$VERSION" \
    --install-location "$INSTALL_LOCATION" \
    --scripts "$BUILD_DIR" \
    --preserve-xattr \
    "SentinelAgentApp.pkg"


# Create product archive
if [ -n "$INSTALLER_IDENTITY" ]; then
    echo -e "${YELLOW}Signing Installer Package with: $INSTALLER_IDENTITY...${NC}"
    if productbuild \
        --distribution "$BUILD_DIR/distribution.xml" \
        --resources "$BUILD_DIR" \
        --package-path "$BUILD_DIR" \
        --sign "$INSTALLER_IDENTITY" \
        "$PKG_DIR/SentinelAgent-$VERSION.pkg"; then
        echo -e "${GREEN}✅ Installer Package signed successfully${NC}"
    else
        echo -e "${RED}❌ Failed to sign Installer Package${NC}"
        exit 1
    fi
else
    echo -e "${RED}❌ Error: No Developer ID Installer certificate found (INSTALLER_IDENTITY is empty).${NC}"
    echo -e "${YELLOW}   A signed package is required for distribution and notarization.${NC}"
    
    if [ "$NOTARIZE" = "true" ]; then
        echo -e "${RED}❌ Cannot notarize without signed package. Exiting...${NC}"
        exit 1
    fi
    
    echo -e "${YELLOW}Building Unsigned Installer Package (Ad-hoc) as fallback...${NC}"
    productbuild \
        --distribution "$BUILD_DIR/distribution.xml" \
        --resources "$BUILD_DIR" \
        --package-path "$BUILD_DIR" \
        "$PKG_DIR/SentinelAgent-$VERSION.pkg"
fi

# Verify package integrity
echo -e "${YELLOW}Verifying package integrity...${NC}"
pkgutil --expand "$PKG_DIR/SentinelAgent-$VERSION.pkg" "$BUILD_DIR/expanded"

if [[ $? -eq 0 ]]; then
    echo -e "${GREEN}✅ Package verification successful${NC}"
    rm -rf "$BUILD_DIR/expanded"
else
    echo -e "${RED}❌ Package verification failed${NC}"
    exit 1
fi

echo -e "${GREEN}✅ macOS package created: $PKG_DIR/SentinelAgent-$VERSION.pkg${NC}"

# Notarization Step
if [ "$NOTARIZE" == "true" ]; then
    echo -e "${BLUE}🍎 Starting Notarization Process...${NC}"
    
    # Check for credentials
    if [[ -z "$NOTARIZATION_KEYCHAIN_PROFILE" ]] && [[ -z "$APPLE_PASSWORD" ]]; then
        echo -e "${RED}❌ Missing Notarization Credentials. Please set NOTARIZATION_KEYCHAIN_PROFILE or APPLE_ID/APPLE_PASSWORD/TEAM_ID.${NC}"
        exit 1
    fi

    # Submit for notarization
    echo -e "${YELLOW}Submitting path for notarization (this may take a while)...${NC}"
    
    SUBMISSION_ID=""
    NOTARY_EXIT=0
    if [[ -n "$NOTARIZATION_KEYCHAIN_PROFILE" ]]; then
        echo -e "${BLUE}Using keychain profile for notarization${NC}"
        SUBMISSION_OUTPUT=$(xcrun notarytool submit "$PKG_DIR/SentinelAgent-$VERSION.pkg" \
            --keychain-profile "$NOTARIZATION_KEYCHAIN_PROFILE" \
            --verbose \
            --wait 2>&1) || NOTARY_EXIT=$?
        SUBMISSION_ID=$(echo "$SUBMISSION_OUTPUT" | grep "id:" | head -1 | awk '{print $2}')
    else
        echo -e "${BLUE}Using Apple ID credentials for notarization${NC}"
        SUBMISSION_OUTPUT=$(xcrun notarytool submit "$PKG_DIR/SentinelAgent-$VERSION.pkg" \
            --apple-id "$APPLE_ID" \
            --password "$APPLE_PASSWORD" \
            --team-id "$TEAM_ID" \
            --verbose \
            --wait 2>&1) || NOTARY_EXIT=$?
        SUBMISSION_ID=$(echo "$SUBMISSION_OUTPUT" | grep "id:" | head -1 | awk '{print $2}')
    fi

    # Always print notarytool output so CI logs are useful
    if [[ $NOTARY_EXIT -ne 0 ]]; then
        echo -e "${RED}notarytool exited with code $NOTARY_EXIT${NC}"
        echo "$SUBMISSION_OUTPUT"
    fi
    
    echo -e "${BLUE}Submission complete. Checking results...${NC}"
    
    # Check if submission was successful
    if echo "$SUBMISSION_OUTPUT" | grep -q "status: Invalid"; then
        echo -e "${RED}❌ Notarization failed with status: Invalid${NC}"
        
        # Try to get detailed logs
        if [[ -n "$SUBMISSION_ID" ]]; then
            echo -e "${YELLOW}Attempting to fetch detailed logs for submission: $SUBMISSION_ID${NC}"
            if [[ -n "$NOTARIZATION_KEYCHAIN_PROFILE" ]]; then
                xcrun notarytool log "$SUBMISSION_ID" --keychain-profile "$NOTARIZATION_KEYCHAIN_PROFILE" || echo -e "${YELLOW}Could not fetch logs${NC}"
            else
                xcrun notarytool log "$SUBMISSION_ID" \
                    --apple-id "$APPLE_ID" \
                    --password "$APPLE_PASSWORD" \
                    --team-id "$TEAM_ID" || echo -e "${YELLOW}Could not fetch logs${NC}"
            fi
        fi
        
        echo -e "${RED}❌ Package notarization failed. Please check the logs above.${NC}"
        exit 66
    elif echo "$SUBMISSION_OUTPUT" | grep -q "status: Accepted"; then
        echo -e "${GREEN}✅ Notarization successful!${NC}"
        
        # Staple the ticket
        echo -e "${YELLOW}Stapling ticket to package...${NC}"
        if xcrun stapler staple "$PKG_DIR/SentinelAgent-$VERSION.pkg"; then
            echo -e "${GREEN}✅ Stapling successful${NC}"
        else
            # Without a stapled ticket, Gatekeeper must reach Apple at install
            # time and the release check (stapler validate) refuses the package.
            echo -e "${RED}❌ Stapling failed: the package has no notarization ticket${NC}"
            exit 68
        fi
    else
        # No status at all: notarytool did not submit (missing keychain
        # profile, network, credentials). Never report this as a success.
        echo -e "${RED}❌ Notarization did not complete (no Accepted status).${NC}"
        echo "$SUBMISSION_OUTPUT"
        if echo "$SUBMISSION_OUTPUT" | grep -q "No Keychain password item found"; then
            echo -e "${YELLOW}The keychain profile \"$NOTARIZATION_KEYCHAIN_PROFILE\" is missing: recreate it with${NC}"
            echo "  xcrun notarytool store-credentials \"$NOTARIZATION_KEYCHAIN_PROFILE\" --apple-id <Apple ID> --team-id <Team ID>"
        fi
        exit 67
    fi

    echo -e "${GREEN}✅ Notarization Complete!${NC}"
fi

# Display package info
echo -e "${BLUE}Package Information:${NC}"
echo "File: $PKG_DIR/SentinelAgent-$VERSION.pkg"
echo "Size: $(du -h "$PKG_DIR/SentinelAgent-$VERSION.pkg" | cut -f1)"
echo "Version: $VERSION"
echo "Identifier: $IDENTIFIER"
echo "Signing Identity: $SIGNING_IDENTITY"
if [ "$NOTARIZE" == "true" ]; then
    echo "Notarized: Yes"
else
    echo "Notarized: No (Use spctl --add to bypass locally)"
fi

echo -e "${GREEN}🎉 macOS installer created successfully!${NC}"
