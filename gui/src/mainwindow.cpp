#include "mainwindow.h"
#include "translator.h"
#include <QApplication>
#include <QVBoxLayout>
#include <QHBoxLayout>
#include <QGridLayout>
#include <QGroupBox>
#include <QLabel>
#include <QPushButton>
#include <QIcon>
#include <QFrame>
#include <QScrollArea>
#include <QJsonDocument>
#include <QJsonArray>
#include <QJsonObject>
#include <QStandardPaths>
#include <QDir>
#include <QPixmap>
#include <QTextBrowser>
#include <QFontDatabase>
#include <QDesktopServices>
#include <QUrl>
#include <QProcess>
#include <QFileIconProvider>
#include <QFileInfo>
#include <QSysInfo>
#include <QFile>
#include <QMessageBox>
#include <QCloseEvent>
#include <QImageReader>
#include <QFileDialog>
#include <QShortcut>
#include <QPointer>
#include <QSharedPointer>
#include <QSignalBlocker>
#include <QThreadPool>
#include <QMetaObject>
#include <cmath>

#ifndef KONVERT_APP_VERSION
#define KONVERT_APP_VERSION "v0.1-beta"
#endif

#include "mainwindow_helpers.h"

MainWindow::MainWindow(QWidget *parent)
    : QMainWindow(parent)
{
    setupUi();

    // Slider her tik'te config yazıp menü senkronu başlatmasın: 400 ms debounce.
    m_saveTimer = new QTimer(this);
    m_saveTimer->setSingleShot(true);
    m_saveTimer->setInterval(400);
    connect(m_saveTimer, &QTimer::timeout, this, &MainWindow::saveSettingsNow);

    m_reloadGuardTimer = new QTimer(this);
    m_reloadGuardTimer->setSingleShot(true);
    m_reloadGuardTimer->setInterval(300);
    connect(m_reloadGuardTimer, &QTimer::timeout, this, [this]() {
        m_isSavingConfig = false;
    });

    m_processMonitorTimer = new QTimer(this);
    m_processMonitorTimer->setInterval(2000);
    connect(m_processMonitorTimer, &QTimer::timeout, this, [this]() {
        updateProcessMonitor(false);
    });
    m_processMonitorTimer->start();

    setupConfigWatcher();

    // Shortcuts & Accessibility (P3-14)
    auto *f1Shortcut = new QShortcut(QKeySequence::HelpContents, this);
    connect(f1Shortcut, &QShortcut::activated, this, [this]() {
        if (m_rootTabWidget) m_rootTabWidget->setCurrentIndex(3);
    });

    auto *quitShortcut = new QShortcut(QKeySequence::Quit, this);
    connect(quitShortcut, &QShortcut::activated, this, &QWidget::close);

    auto *closeShortcut = new QShortcut(QKeySequence::Close, this);
    connect(closeShortcut, &QShortcut::activated, this, &QWidget::close);

    auto *refreshShortcut = new QShortcut(QKeySequence::Refresh, this);
    connect(refreshShortcut, &QShortcut::activated, this, [this]() {
        loadHistoryData();
        updateProcessMonitor(true);
    });

    setWindowTitle("Konvert");
    setWindowIcon(QIcon(":/logo.svg"));
    resize(700, 740);
}

QString MainWindow::currentLanguage() const {
    return AppTranslator::getActiveLanguage(m_config.language);
}

QWidget* MainWindow::createCard(const QString &title, QWidget *contentWidget) {
    auto *frame = new QFrame(this);
    frame->setObjectName("konvertCard");
    frame->setFrameShape(QFrame::StyledPanel);
    frame->setStyleSheet(
        "QFrame#konvertCard { "
        "  border: 1px solid palette(midlight); "
        "  border-radius: 8px; "
        "  background-color: palette(alternate-base); "
        "  margin-top: 4px; "
        "  margin-bottom: 8px; "
        "}"
    );

    auto *layout = new QVBoxLayout(frame);
    layout->setContentsMargins(16, 14, 16, 14);

    if (!title.isEmpty()) {
        auto *lblTitle = new QLabel(QString("<b>%1</b>").arg(title.toHtmlEscaped()), frame);
        lblTitle->setStyleSheet("font-size: 1.0em; border: none; background: transparent;");
        layout->addWidget(lblTitle);

        auto *sep = new QFrame(frame);
        sep->setFrameShape(QFrame::HLine);
        sep->setStyleSheet("background-color: palette(midlight); max-height: 1px; margin-bottom: 8px; border: none;");
        layout->addWidget(sep);
    }

    layout->addWidget(contentWidget);

    return frame;
}

QCheckBox* MainWindow::createActionCheckBox(
    const QString &id,
    const QString &label,
    const QString &tooltip,
    const QString &iconName,
    QWidget *parent
) {
    auto *cb = new QCheckBox(label, parent);
    if (!iconName.isEmpty()) {
        QIcon ic = QIcon::fromTheme(iconName);
        if (ic.isNull()) {
            QString fallback = iconName;
            fallback.remove("-symbolic");
            if (fallback.startsWith("konvert-")) {
                if (fallback == "konvert-image") fallback = "image-x-generic";
                else if (fallback == "konvert-video") fallback = "video-x-generic";
                else if (fallback == "konvert-audio") fallback = "audio-x-generic";
                else if (fallback == "konvert-document") fallback = "x-office-document";
                else if (fallback == "konvert-compress") fallback = "transform-scale";
                else if (fallback == "konvert-shield") fallback = "security-high";
                else if (fallback == "konvert-monitor") fallback = "video-display";
                else if (fallback == "konvert-globe") fallback = "network-workgroup";
                else if (fallback == "konvert-mail") fallback = "mail-attachment";
                else if (fallback == "konvert-folder") fallback = "folder-pictures";
                else if (fallback == "konvert-layers") fallback = "x-office-document";
                else if (fallback == "konvert-scaling") fallback = "transform-scale";
            }
            ic = QIcon::fromTheme(fallback);
        }
        cb->setIcon(ic);
    }
    if (!tooltip.isEmpty()) {
        cb->setToolTip(tooltip);
    }
    cb->setProperty("actionId", id);
    cb->setChecked(m_config.enabledActions.contains(id));
    cb->setStyleSheet("QCheckBox { font-size: 1.0em; padding: 4px 0; }");

    connect(cb, &QCheckBox::toggled, this, &MainWindow::onActionCheckChanged);
    m_actionCheckBoxes.append(cb);
    return cb;
}

void MainWindow::setupUi() {
    m_actionCheckBoxes.clear();
    m_videoLosslessWarnLabel = nullptr;
    m_depsStatusEdit = nullptr;
    m_lastMonitoredPid = -2;
    if (auto *oldCentral = takeCentralWidget()) {
        oldCentral->hide();
        oldCentral->deleteLater();
    }

    auto *central = new QWidget(this);
    auto *mainLayout = new QVBoxLayout(central);
    mainLayout->setContentsMargins(12, 12, 12, 12);

    m_rootTabWidget = new QTabWidget(this);
    m_rootTabWidget->setStyleSheet("QTabWidget::pane { border: 1px solid palette(midlight); border-radius: 6px; }");

    const QString lang = currentLanguage();
    m_rootTabWidget->addTab(createConvertTab(), QIcon::fromTheme("document-edit-symbolic"), trKey("tab_convert", lang));
    const int historyTabIndex = m_rootTabWidget->addTab(createHistoryTab(), QIcon::fromTheme("view-history-symbolic"), trKey("tab_history", lang));
    m_settingsTabIndex = m_rootTabWidget->addTab(createSettingsTab(), QIcon::fromTheme("configure-symbolic", QIcon::fromTheme("preferences-system-symbolic")), trKey("tab_settings", lang));
    m_rootTabWidget->addTab(createAboutTab(), QIcon::fromTheme("help-about-symbolic"), trKey("tab_about", lang));

    // CLI'den yapılan dönüşümler sekme açılınca tembel olarak yüklensin.
    connect(m_rootTabWidget, &QTabWidget::currentChanged, this, [this, historyTabIndex](int index) {
        if (index == historyTabIndex) {
            loadHistoryData();
        } else if (index == m_settingsTabIndex) {
            updateProcessMonitor(true);
        }
    });

    mainLayout->addWidget(m_rootTabWidget);
    setCentralWidget(central);
}

void MainWindow::onActionCheckChanged() {
    QStringList enabled;
    for (auto *cb : m_actionCheckBoxes) {
        if (cb->isChecked()) {
            enabled.append(cb->property("actionId").toString());
        }
    }
    m_config.enabledActions = enabled;
    saveSettings();
}

void MainWindow::captureScreenshots(const QString &outputDir) {
    QDir().mkpath(outputDir);
    resize(740, 780);
    show();
    QApplication::processEvents();

    if (m_rootTabWidget) {
        m_rootTabWidget->setCurrentIndex(0);
        QApplication::processEvents();
        grab().save(QDir(outputDir).filePath("screenshot_convert.png"));

        m_rootTabWidget->setCurrentIndex(1);
        if (m_historyTable && m_historyTable->rowCount() > 0) {
            m_historyTable->selectRow(0);
        }
        QApplication::processEvents();
        grab().save(QDir(outputDir).filePath("screenshot_history.png"));

        m_rootTabWidget->setCurrentIndex(2);
        QApplication::processEvents();
        grab().save(QDir(outputDir).filePath("screenshot_settings.png"));

        m_rootTabWidget->setCurrentIndex(3);
        QApplication::processEvents();
        grab().save(QDir(outputDir).filePath("screenshot_about.png"));
    }
}

void MainWindow::onLanguageChanged(int index) {
    if (!m_langCombo) return;
    QString langCode = m_langCombo->itemData(index).toString();
    if (m_config.language != langCode) {
        const int prevTab = m_rootTabWidget ? m_rootTabWidget->currentIndex() : 0;
        m_config.language = langCode;
        saveSettings();
        QTimer::singleShot(0, this, [this, prevTab]() {
            setupUi();
            if (m_rootTabWidget && prevTab >= 0 && prevTab < m_rootTabWidget->count()) {
                m_rootTabWidget->setCurrentIndex(prevTab);
            }
        });
    }
}

void MainWindow::saveSettings() {
    if (m_saveTimer) {
        m_saveTimer->start();
    } else {
        saveSettingsNow();
    }
}

void MainWindow::runKonvertCommandAsync(
    QPushButton *btn,
    const QStringList &args,
    std::function<void(bool, const QString &)> onDone
) {
    QPointer<QPushButton> btnPtr(btn);
    if (btnPtr) {
        btnPtr->setEnabled(false);
    }

    auto *proc = new QProcess(this);
    auto completed = QSharedPointer<bool>::create(false);

    connect(proc, QOverload<int, QProcess::ExitStatus>::of(&QProcess::finished),
        this, [this, proc, btnPtr, completed, cb = onDone](int exitCode, QProcess::ExitStatus exitStatus) {
            if (*completed) return;
            *completed = true;
            if (btnPtr) {
                btnPtr->setEnabled(true);
            }
            QString out = QString::fromUtf8(proc->readAllStandardOutput()).trimmed();
            const QString err = QString::fromUtf8(proc->readAllStandardError()).trimmed();
            if (out.isEmpty()) {
                out = err;
            } else if (!err.isEmpty() && (exitStatus != QProcess::NormalExit || exitCode != 0)) {
                out += "\n" + err;
            }
            const bool ok = (exitStatus == QProcess::NormalExit && exitCode == 0);
            proc->deleteLater();
            if (cb) cb(ok, out);
        });

    connect(proc, &QProcess::errorOccurred,
        this, [this, proc, btnPtr, completed, cb = onDone](QProcess::ProcessError) {
            if (*completed) return;
            *completed = true;
            if (btnPtr) {
                btnPtr->setEnabled(true);
            }
            const QString errMsg = proc->errorString();
            proc->deleteLater();
            if (cb) cb(false, errMsg);
        });

    proc->start(ConfigManager::findKonvertBinary(), args);
}

void MainWindow::saveSettingsNow() {
    m_isSavingConfig = true;
    if (m_reloadGuardTimer) {
        m_reloadGuardTimer->stop();
    }
    m_config.saveAsync(this, [this](bool ok) {
        if (!ok) {
            const QString lang = currentLanguage();
            QMessageBox::warning(
                this,
                trKey("msg_save_err_title", lang),
                trKey("msg_save_err_body", lang));
        }
        const QString configPath = ConfigManager::getConfigPath();
        if (m_configWatcher && QFile::exists(configPath) && !m_configWatcher->files().contains(configPath)) {
            m_configWatcher->addPath(configPath);
        }
        if (m_reloadGuardTimer) {
            m_reloadGuardTimer->start();
        } else {
            m_isSavingConfig = false;
        }
    });
}

void MainWindow::flushSettingsSync() {
    m_isSavingConfig = true;
    if (m_reloadGuardTimer) {
        m_reloadGuardTimer->stop();
    }
    m_config.save();
    m_isSavingConfig = false;
}

void MainWindow::setupConfigWatcher() {
    const QString configPath = ConfigManager::getConfigPath();
    const QString configDir = QFileInfo(configPath).absolutePath();
    QDir().mkpath(configDir);

    if (!m_configWatcher) {
        m_configWatcher = new QFileSystemWatcher(this);
    }
    if (!m_configWatcher->directories().contains(configDir)) {
        m_configWatcher->addPath(configDir);
    }
    if (QFile::exists(configPath) && !m_configWatcher->files().contains(configPath)) {
        m_configWatcher->addPath(configPath);
    }

    auto handleFsEvent = [this, configPath]() {
        if (m_configWatcher && QFile::exists(configPath) && !m_configWatcher->files().contains(configPath)) {
            m_configWatcher->addPath(configPath);
        }
        if (m_isSavingConfig || (m_saveTimer && m_saveTimer->isActive())) {
            return;
        }
        reloadConfigToUi();
    };

    connect(m_configWatcher, &QFileSystemWatcher::fileChanged, this, [handleFsEvent](const QString &) {
        handleFsEvent();
    });
    connect(m_configWatcher, &QFileSystemWatcher::directoryChanged, this, [handleFsEvent](const QString &) {
        handleFsEvent();
    });
}

void MainWindow::reloadConfigToUi() {
    m_config.load();

    if (m_photoQualitySlider) {
        const QSignalBlocker blocker(m_photoQualitySlider);
        m_photoQualitySlider->setValue(m_config.imageQuality);
        m_photoQualitySlider->setEnabled(!m_config.imageLossless);
    }
    if (m_photoQualityLabel) {
        m_photoQualityLabel->setText(QString("%1%").arg(m_config.imageQuality));
    }
    if (m_photoLosslessCheck) {
        const QSignalBlocker blocker(m_photoLosslessCheck);
        m_photoLosslessCheck->setChecked(m_config.imageLossless);
    }

    if (m_videoCrfSlider) {
        const QSignalBlocker blocker(m_videoCrfSlider);
        m_videoCrfSlider->setValue(m_config.videoCrf);
        m_videoCrfSlider->setEnabled(!m_config.videoLossless);
    }
    if (m_videoCrfLabel) {
        m_videoCrfLabel->setText(QString::number(m_config.videoCrf));
    }
    if (m_videoPresetCombo) {
        const QSignalBlocker blocker(m_videoPresetCombo);
        int idx = m_videoPresetCombo->findText(m_config.videoPreset);
        if (idx >= 0) m_videoPresetCombo->setCurrentIndex(idx);
    }
    if (m_videoLosslessCheck) {
        const QSignalBlocker blocker(m_videoLosslessCheck);
        m_videoLosslessCheck->setChecked(m_config.videoLossless);
    }
    if (m_videoLosslessWarnLabel) {
        m_videoLosslessWarnLabel->setVisible(m_config.videoLossless);
    }
    if (m_videoHwaccelCombo) {
        const QSignalBlocker blocker(m_videoHwaccelCombo);
        for (int i = 0; i < m_videoHwaccelCombo->count(); ++i) {
            if (m_videoHwaccelCombo->itemData(i).toString() == m_config.videoHwaccel) {
                m_videoHwaccelCombo->setCurrentIndex(i);
                break;
            }
        }
    }

    if (m_audioBitrateCombo) {
        const QSignalBlocker blocker(m_audioBitrateCombo);
        int idx = m_audioBitrateCombo->findText(m_config.audioBitrate);
        if (idx >= 0) m_audioBitrateCombo->setCurrentIndex(idx);
    }
    if (m_pdfDpiSpin) {
        const QSignalBlocker blocker(m_pdfDpiSpin);
        m_pdfDpiSpin->setValue(m_config.pdfDpi);
    }
    if (m_notifyCheck) {
        const QSignalBlocker blocker(m_notifyCheck);
        m_notifyCheck->setChecked(m_config.notificationEnabled);
    }
    if (m_outputDirEdit) {
        const QSignalBlocker blocker(m_outputDirEdit);
        m_outputDirEdit->setText(m_config.outputDirectory);
    }
    if (m_namingModeCombo) {
        const QSignalBlocker blocker(m_namingModeCombo);
        int idx = m_namingModeCombo->findData(m_config.namingMode);
        m_namingModeCombo->setCurrentIndex(idx >= 0 ? idx : 0);
    }
    if (m_deleteOriginalCheck) {
        const QSignalBlocker blocker(m_deleteOriginalCheck);
        m_deleteOriginalCheck->setChecked(m_config.deleteOriginal);
    }
    if (m_skipSameExtCheck) {
        const QSignalBlocker blocker(m_skipSameExtCheck);
        m_skipSameExtCheck->setChecked(m_config.skipSameExt);
    }
    if (m_langCombo) {
        const QSignalBlocker blocker(m_langCombo);
        selectComboLanguage(m_langCombo, m_config.language);
    }

    for (auto *cb : m_actionCheckBoxes) {
        if (cb) {
            const QSignalBlocker blocker(cb);
            QString id = cb->property("actionId").toString();
            cb->setChecked(m_config.enabledActions.contains(id));
        }
    }
}

void MainWindow::closeEvent(QCloseEvent *event) {
    if (m_saveTimer && m_saveTimer->isActive()) {
        m_saveTimer->stop();
        flushSettingsSync();
    }
    QMainWindow::closeEvent(event);
}
