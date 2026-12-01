#pragma once

#include "translator.h"
#include <QComboBox>
#include <QString>

inline QString trKey(const QString &key, const QString &lang) {
    return AppTranslator::tr(key, lang);
}

inline void selectComboLanguage(QComboBox *combo, const QString &langCode) {
    if (!combo) return;
    int idx = combo->findData(langCode);
    if (idx < 0) {
        if (langCode.isEmpty() || langCode == "auto") {
            idx = 0;
        } else {
            combo->addItem(langCode, langCode);
            idx = combo->count() - 1;
        }
    }
    combo->setCurrentIndex(idx);
}
