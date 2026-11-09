//! Решение по одному узлу: база (снимки) x диск x облако. Таблица из наблюдений за Insync.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Missing,
    Same,
    Changed,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    LocalEditCloudEdit,
    LocalEditCloudDelete,
    LocalEditUnsync,
    LocalDeleteCloudEdit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Nothing,
    Upload,
    Download,
    TrashLocal,
    TrashCloud,
    Forget,
    Conflict(Kind),
}

/// `has_base`: узел уже синхронизировался. `synced`: узел выбран для синхронизации.
/// Side считается относительно базы; без базы Changed = новый.
pub fn decide(has_base: bool, synced: bool, local: Side, cloud: Side) -> Action {
    use Action::*;
    use Side::*;
    if !synced {
        // ponytail: не выбранный узел не трогаем, кроме локальной правки.
        return if local == Changed {
            Conflict(Kind::LocalEditUnsync)
        } else {
            Nothing
        };
    }
    match (has_base, local, cloud) {
        (_, Missing, Missing) => Forget,
        (true, Same, Same) => Nothing,
        (true, Same, Changed) | (false, Missing, Changed) => Download,
        (true, Same, Missing) => TrashLocal,
        (true, Changed, Same) | (false, Changed, Missing) => Upload,
        (true, Changed, Changed) | (false, Changed, Changed) => {
            Conflict(Kind::LocalEditCloudEdit)
        }
        (true, Changed, Missing) => Conflict(Kind::LocalEditCloudDelete),
        (true, Missing, Same) => TrashCloud,
        (true, Missing, Changed) => Conflict(Kind::LocalDeleteCloudEdit),
        // без базы Same невозможен; считаем изменением
        (false, Same, c) => decide(false, true, Changed, c),
        (false, l, Same) => decide(false, true, l, Changed),
    }
}

#[cfg(test)]
mod tests {
    use super::Action::*;
    use super::Kind::*;
    use super::Side::*;
    use super::*;

    #[test]
    fn table() {
        let t = [
            (Same, Same, Nothing),
            (Same, Changed, Download),
            (Same, Missing, TrashLocal),
            (Changed, Same, Upload),
            (Changed, Changed, Conflict(LocalEditCloudEdit)),
            (Changed, Missing, Conflict(LocalEditCloudDelete)),
            (Missing, Same, TrashCloud),
            (Missing, Changed, Conflict(LocalDeleteCloudEdit)),
            (Missing, Missing, Forget),
        ];
        for (l, c, a) in t {
            assert_eq!(decide(true, true, l, c), a, "{l:?}/{c:?}");
        }
        assert_eq!(decide(false, true, Changed, Missing), Upload);
        assert_eq!(decide(false, true, Missing, Changed), Download);
        assert_eq!(decide(false, true, Changed, Changed), Conflict(LocalEditCloudEdit));
        assert_eq!(decide(true, false, Changed, Same), Conflict(LocalEditUnsync));
        assert_eq!(decide(true, false, Same, Changed), Nothing);
    }
}
